# Swarmoo Technical Specification

> **Status**: Ready for implementation (synthesized from all 22 settled architectural and product decisions in `docs/PRD.md` and `docs/ARCHITECTURE.md`; local spec only).
> **Delivery Strategy**: Single cohesive release implementing the full specification — no MVP phase splits, no speculative abstractions, no defensive bloat.

---

## Problem Statement

Developers running multiple local Coding CLIs (Claude Code, Codex, AGY, OpenCode, Pi, dsh-tui) face fragmented terminals, opaque background processes, runaway token burn, and fragile multi-agent workflows:

- Each CLI manages its own session, extensions, and native sub-agent behavior, making cross-engine collaboration, unified cost attribution, and hard circuit-breaking impossible.
- Naive multi-agent setups degrade into "agent theater" — long-lived bots chatting in circles, polluting Git branches, rotting their context windows, and burning flagship subscription quotas without producing verified work.
- Existing orchestrators either wrap Electron/WebView with heavy memory overhead, require cloud accounts or API keys, introduce sprawling overlapping domain concepts, or leave weak-sandbox CLIs free to run destructive commands (`git push`, `git reset --hard`, cross-repo deletes).
- Valuable subscription quota expires unused right before reset windows, while reusable prompt workflows and project setups remain tangled with host paths, `.env` secrets, and local chat history.

## Solution

**Swarmoo** is a native Rust (Edition 2024), single-binary local orchestration hub for multi-engine Coding CLIs across Windows, Linux, and macOS:

- **One Headless Daemon, Multiple Clients**: A resident local daemon (`~/.swarmoo/`) owns PTY sessions, SQLite WAL state, durable scheduling, Git Worktrees, quota probes, and optional remote access. A native `egui`+`wgpu` Desktop GUI, a lightweight `ratatui` TUI, zero-intrusion CLI subcommands, a minimal stdio MCP server, and an opt-in pure-Rust Remote Web UI all attach to the same daemon.
- **Strictly 6 Core Entities**: `Bot`, `Project`, `Chat` (with Swarm sub-topics), `Inbox` (Attention-First Global User Inbox + Bot Inbox), `Blackboard` (versioned CAS state + Kanban task view), and `Scheduler`.
- **Human Super-Bot Control**: The human sits at the top of the priority hierarchy (`Human > Admin > Worker`) with default soft-preemption and instant `Ctrl+C` hard interrupt inside any Bot's native 1:1 PTY.
- **Unified, Anti-Fragile Multi-Bot Execution**: Every multi-Bot workflow (including same-engine swarms) runs through Swarmoo's Blackboard and Inbox, with Bare Profile isolation disabling CLI-native multi-agent spawning. Built-in guardrails enforce 1 resident Admin + ephemeral Worktree Workers, mandatory Proof-of-Work (PoW) + heterogeneous read-only review, 4-slot model tiering, hard circuit breaking, Hot Handoff failover, dual-layer `PATH`/git shim gates, and 3-tier anti-rot memory.
- **Visual, Zero-Trust, and Shareable**: Reuses local OAuth logins without ever reading or storing credentials; renders interactive build-time-embedded 10-state/3-theme JRPG collaboration maps; supports opt-in Sleepytoken idle-quota utilization; and packages Lauren Tan (`poteto-method`) prompts and sanitized Project Templates for safe sharing.

---

## User Stories

1. As a developer, I want to launch `swarmoo` as a single native binary on Windows, Linux, or macOS from any working directory (including `/`), so that I get zero Electron overhead and zero external asset-path failures.
2. As a developer, I want launching the Desktop GUI to automatically attach to an existing background Daemon or silently spawn one, so that I do not have to manage daemon lifecycles manually.
3. As a developer, I want the background Daemon to stay resident when I close the GUI window, with tray/status-bar controls and optional `launchd`/`systemd`/Task Scheduler service installation, so that long-running Bot swarms keep working uninterrupted.
4. As a developer, I want Swarmoo to consolidate all local databases, configs, profiles, shims, worktrees, backups, and logs under `~/.swarmoo/` (overridable via `SWARMOO_HOME`), so that state is predictable, portable, and easy to isolate.
5. As a developer, I want the Daemon to inhibit OS sleep (`caffeinate` on macOS, `systemd-inhibit` on Linux, `SetThreadExecutionState` on Windows) while active tasks are running, so that overnight or long builds do not stall mid-execution.
6. As a developer, I want each Bot to run my locally installed Coding CLI directly inside a 1:1 native PTY reusing my existing OAuth/subscription login without Swarmoo ever reading, parsing, or storing tokens or API keys, so that my credentials stay strictly zero-trust.
7. As a developer, I want Swarmoo to emit zero telemetry, require zero cloud accounts, and initiate zero outbound network requests unless I explicitly enable Remote Access or configure an optional custom LLM API, so that my workspace remains local-first and private.
8. As a developer, I want to switch both the Desktop GUI and TUI between English and Chinese (`EN`/`ZH`) and assign localized Bot nicknames from built-in bilingual pools (e.g., `大超`, `小美`, `阿狗` / `Bob`, `Alice`, `Allen`), so that the workspace feels natural in either language.
9. As a developer, I want to create a Project bound to one primary Git repository plus optional read-only reference repositories, with one resident Admin Bot, a shared Chat, and a Blackboard, so that collaboration is cleanly scoped to a codebase.
10. As a developer, I want the entire workspace to use strictly 6 core concepts (`Bot`, `Project`, `Chat`, `Inbox`, `Blackboard`, `Scheduler`) — with Kanban as a view of Blackboard tasks and Swarm group discussions as Chat sub-topics — so that I never juggle redundant orchestration abstractions.
11. As a human operator, I want to be modeled as the highest-priority Super-Bot (`Human > Admin > Worker`) whose Chat, Inbox, or quick-bar inputs soft-preempt lower-priority Bot work after the current atomic step, so that my instructions always take precedence without corrupting in-flight actions.
12. As a human operator, I want to jump into any Bot's PTY and press `Ctrl+C` (`0x03`) at any time for an immediate hard interrupt, so that I can stop a runaway or mistaken action instantly.
13. As a human operator, I want un-mentioned messages in Project Chat to route to the Project Admin Bot by default while explicit `@Bot` mentions route directly to the named Bot at Human priority, so that delegating and intervening both feel effortless.
14. As a developer, I want each Project to run one resident Admin Bot and spawn ephemeral task-scoped Worker Bots that are destroyed after acceptance, so that idle persistent role-bots do not cause multi-agent theater chatter or branch pollution.
15. As a developer, I want every Bot to report its status through a unified 10-state FSM (`Idle`, `Thinking`, `Coding`, `Running`, `Communicating`, `Reviewing`, `WaitingHuman`, `Done`, `Error`, `Sleeping`) detected via OSC sequences, TOML screen manifests, and lightweight hooks, so that all engines are observable through one consistent model.
16. As a developer, I want full Tier-1 deep integration for Claude Code, Codex, and AGY (Bare Profile isolation, OSC/screen + hook state detection, precise quota probes, native sandbox flags, and default Sleepytoken eligibility), so that my primary CLIs run with maximum reliability and safety.
17. As a developer, I want generic Tier-2 PTY integration for OpenCode, Pi, and dsh-tui (PTY adapter, `swarmoo` CLI subcommands, `PATH`/git shim gate, log rate-limit matching, and external stop hooks), so that I can orchestrate heterogeneous CLIs without waiting for custom engine APIs.
18. As a developer, I want Worker Bots to launch in Bare Profile mode by default (and Admin Bots optionally), stripping user MCPs, Skills, Plugins, `AGENTS.md`, and auto-memory while preserving whitelisted OAuth login state, so that background Workers run cleanly and predictably.
19. As a developer, I want Bare Profile mode to explicitly disable each CLI's native multi-agent/Swarm features so that all multi-Bot collaboration (even same-engine) flows exclusively through Swarmoo's Blackboard, Inbox, and Scheduler, ensuring unified cost tracking, circuit breaking, and JRPG sync.
20. As a Bot running inside any of the 6 CLIs, I want zero-intrusion `swarmoo` CLI subcommands (`inbox`, `bb`, `chat`, `status`, and `msg` shorthand) that auto-read `SWARMOO_BOT_ID` and `SWARMOO_PROJECT_ID`, so that I can coordinate without heavy prompt or tool overhead.
21. As a Bot running in Bare Profile mode, I want an optional minimal stdio `swarmoo mcp` server exposing only 5–8 core collaboration tools, so that I get structured tool calls when needed without bloating context with dozens of schemas.
22. As a developer, I want all Bot wakes and messages to travel through a single persistent, deduplicated, retry-capable `event_queue` that survives Daemon restarts and injects into PTYs via bracketed paste with a 300ms submit delay while refusing to type over `WaitingHuman` prompts, so that notifications are never lost or mangled.
23. As a developer, I want multi-role Bot creation (`Admin`, `Planner`, `Worker`, `Reviewer`) with automatic role defaults (`model_slot`, `bare_profile`, read-only permissions, and worktree isolation) driven uniformly over Blackboard and Inbox across same-engine or mixed-engine teams, so that Plan & Delegate, Lead + Sidekick, and Executor + Advisor workflows work naturally through standard Bot spawning.
24. As a Bot or Admin, I want Blackboard entries namespaced by `Project`, `Swarm`, and `Bot` with server-issued canonical keys and atomic version-checked CAS updates that return the latest version on conflict, so that concurrent Bots never silently overwrite shared decisions.
25. As a developer, I want a Kanban view backed directly by the Blackboard task table tracking task DAG dependencies, assignees, branches, PoW status, and review rounds, so that I can inspect execution progress without a separate task system.
26. As a developer, I want each Worker task to execute in an isolated Git Worktree and branch while the primary repository remains clean/read-only for Admin viewing, so that parallel Workers never race on the working tree.
27. As a developer, I want a declarative `workspace.yaml` to bootstrap each Worktree with `.env`/read-only local config injection, CoW/symlink reuse of dependency caches (`node_modules`, `target`), and file-write path allowlists, so that fresh Worktrees build quickly without environment drift.
28. As a developer, I want Worktree and Bot teardown to forcibly terminate the entire child OS process tree (Unix `-pgid` or Windows Job Object), so that orphaned dev servers and file watchers never leak in the background.
29. As a developer, I want a default `tiered` security mode that auto-allows edits, builds, tests, and local `git commit` inside the isolated Worktree (with `core.fsmonitor=false` and `core.hooksPath=/dev/null`) while routing `git push`, main-branch merges, `git reset --hard`, cross-Worktree deletes, and external side effects to the Global User Inbox, so that Bots stay fast on safe work and safe on dangerous work.
30. As a developer, I want an optional per-Project or per-Bot `yolo` toggle that skips routine approval gates while still escalating interactive CLI stalls and circuit-breaker errors to the Global User Inbox, so that I can trade approval friction for full autonomy when appropriate.
31. As a developer, I want a per-Bot runtime `PATH`/git shim layered on top of native Tier-1 sandboxes across all 6 CLIs (especially Tier-2 weak-sandbox CLIs) that intercepts guarded commands, suspends them, and awaits my Inbox approval or rejection, so that no CLI can bypass the tiered safety boundary.
32. As a developer, I want Workers to be blocked from marking a task `Done` or `Ready for Review` until they attach a verifiable Proof-of-Work payload (actual build/test commands, exit codes, concise output summary, and `git diff --stat`), so that unverified claims never reach my Inbox.
33. As a developer, I want a heterogeneous Reviewer Bot (running a different model/engine from the Coder in read-only, zero-write-tools mode) to review diffs and back every blocking comment with `file:line` and reproduction evidence, so that reviews catch real defects without modifying code behind the Coder's back.
34. As a developer, I want blocking review findings to trigger at most 1 automatic rework round before escalating unresolved issues to the Global User Inbox, so that Coder and Reviewer never enter infinite ping-pong loops.
35. As a developer, I want an Attention-First Global User Inbox that surfaces only 4 high-signal cross-Project categories (`decision`, `approval`, `blocker`, `deliverable` with PoW) while folding internal Bot chatter, so that my attention is spent exclusively on actions requiring human judgment.
36. As a Bot, I want a dedicated Bot Inbox for directed task assignments, advisor queries, error reports, and wakes, so that inter-Bot coordination stays decoupled from the human's Inbox.
37. As a developer, I want the Desktop GUI (`egui`+`wgpu`) to render live Bot PTYs directly from `swarmoo-vt::RenderFrame` with glyph grids, cursor, text selection, IME composition, and virtualized scrollback (10k lines in `<50ms`) without any WebView, so that terminal interaction feels instantaneous.
38. As a developer, I want the Desktop GUI to provide complete workspaces for Project/Bot/Template management, Chat & Swarm sub-topics, Global User Inbox, Blackboard Kanban, Prompt management, Quota dashboards, and Remote Access controls, so that every workflow is accessible from one native window.
39. As a developer working in a terminal or remote shell, I want `swarmoo tui` (`ratatui`+`crossterm`) to attach to the Daemon with full mouse and keyboard support for switching and directly operating Bot PTYs, so that I have a lightweight terminal control plane without Desktop GUI bloat.
40. As a developer, I want each Project to render a live JRPG pixel-art collaboration map using build-time-embedded sprites (zero runtime image generation) reflecting the Human Super-Bot avatar and each Bot's current 10-state animation, so that swarm health is glanceable and fun.
41. As a developer, I want to pick among 3 built-in JRPG scene themes per Project — **Heroes vs. Demon Lord (`勇者打魔王`)**, **Office Simulator (`办公室模拟`)**, and **Classroom (`上课教室`)** — so that each Project matches my preferred visual metaphor.
42. As a developer, I want the JRPG map to act as an interactive command surface where clicking any Bot immediately focuses its PTY/details panel and clicking any flying message bubble opens the corresponding Chat thread or Inbox item, so that visual monitoring connects directly to action.
43. As a developer, I want Remote Access to be OFF by default with one-click start/stop using a pure-Rust Cloudflare Quick Tunnel (no `cloudflared` binary, no SSH), Ed25519-signed bookmark announcements, and direct LAN HTTP/WS access, so that I can check in remotely without external tunnel dependencies or SSH exposure.
44. As a developer, I want password/cookie authentication on the embedded Remote Web SPA, so that exposed tunnel or LAN sessions remain protected without requiring a cloud account.
45. As a remote developer on a phone or browser, I want the Remote Web SPA to provide both live `xterm.js` Bot PTY control and a Global Inbox approval drawer over the same WebSocket channel, so that I can unblock approvals and inspect PTYs from anywhere.
46. As a developer, I want unified Daemon-level quota probing (Codex `.jsonl`/`.zst` `rate_limits`, Claude session error tails/recovery, AGY `agy usage --json`, and Tier-2 log matching + external fail-closed stop hooks) without redundant per-window polling, so that quota visibility is accurate and lightweight.
47. As a developer, I want a real-time cost attribution ledger recording duration, turns, estimated consumption, sliding-window headroom, and breaker trips by Project, Bot, role, and model, so that I can see exactly where subscription budget goes.
48. As a developer, I want mandatory 4-slot model tiering (`Planner`, `Coder`, `Reviewer`, `Automation/Summarizer`) that locks background automation and summarization to low-cost models by default and gates flagship models behind explicit policy, so that cheap chores never burn expensive quotas.
49. As a developer, I want all polling, state detection, and event routing to run 100% deterministically in Rust with zero idle LLM calls, so that waiting Bots burn zero tokens.
50. As a developer, I want a hard circuit breaker that immediately freezes a Bot into `Error`, saves a state snapshot, and pushes a high-priority `blocker` into Global User Inbox on 3 consecutive identical errors, max-turn/budget overrun, or stall timeout, so that stuck loops cannot incinerate quota.
51. As a developer, I want multi-account (`CLAUDE_CONFIG_DIR`/`CODEX_HOME`) and cross-engine Hot Handoff that creates a checkpoint commit and structured `handoff.md` when a Bot hits rate limits or `reserve_percent` and resumes seamlessly on a fallback account/engine on the same Worktree branch, so that quota ceilings do not abort in-flight work.
52. As a developer, I want a pluggable reset-card / quota-renewal command hook in config with customizable trigger conditions per CLI/user, so that I can wire quota renewal workflows without hardcoding private vendor endpoints.
53. As a developer, I want Swarmoo to require zero built-in LLM API keys by default (delegating summarization/compaction/picking to cheap CLI Bots), while offering an optional custom OpenAI-compatible API endpoint in settings, so that I can optionally accelerate background summaries without losing zero-key usability.
54. As a developer, I want Sleepytoken idle-quota utilization to be OFF by default and explicitly enabled per Project/engine with granular source checkboxes (Swarmoo sessions, Markdown/Obsidian directories, repo `TODO/ROADMAP/IDEAS.md`, `gh` Issues), so that autonomous work never runs without my consent.
55. As a developer, I want all candidate Sleepytoken ideas to pass through mandatory `ideas::redact` secret scrubbing (stripping API keys, tokens, passwords, and sensitive emails) before reaching the idea Picker, so that private data never leaks into autonomous prompts.
56. As a developer, I want Sleepytoken to trigger only when quota reset is `<=2h` away and remaining quota is `>=20%` (both configurable), pick unimplemented ideas with a cheap Picker, execute on native-sandbox Tier-1 engines by default (overridable) inside a `sleepytoken/<date>-<idea>` Worktree branch, and deliver a PoW report to my Global User Inbox without auto-pushing outside YOLO, so that expiring quota converts into safe, reviewable PR-ready work.
57. As a developer, I want a 3-tier memory architecture instead of a single flat `MEMORY.md` — a `<=1.5K`-token Hot startup injection of hard constraints and active Blackboard pointers, an on-demand Warm layer (SQLite FTS5 + CAS Blackboard + Repo-as-Truth `SPEC`/`ADR`/`NOTES`), and a Cold archive of transcripts — so that Bots stay grounded without prompt bloat.
58. As a developer, I want automated and scheduled jobs to execute in short-lived isolated sub-sessions and write back concise summaries only, so that routine tasks never pollute the main conversation context.
59. As a developer, I want Bot sessions reaching ~60% context budget or completing a milestone to trigger read-only (zero-write-tools) compaction into a structured `handoff.md`, restart the PTY cleanly, and resume from `handoff.md`, so that long tasks resist context rot and compaction can never mutate source code.
60. As a developer, I want a GUI Prompt Manager organizing Markdown+YAML prompts by role/workflow (`Admin`, `Planner`, `Worker`, `Reviewer`, `Sleepytoken Picker`, `Memory Compactor`), authored with Lauren Tan's 4-step `poteto-method`, with view, edit, and one-click reset to built-in defaults, so that prompts stay crisp and maintainable.
61. As a developer, I want one-click export of all prompts to `prompts.zip` and overwrite import from a ZIP that always creates an automatic timestamped local snapshot backup (`~/.swarmoo/backups/prompts-<timestamp>.zip`) with one-click rollback, so that importing shared prompt packs can never destroy my tuned prompts.
62. As a developer, I want one-click Project Template export (ZIP/YAML capturing Bot roles, model tiering, custom prompt overrides, Blackboard key conventions, `workspace.yaml`, and JRPG theme) enforced by mandatory sanitization that strips or rejects absolute host paths, `.env` contents, secrets, chat transcripts, and account IDs, so that I can safely share templates and apply them to new Projects.

---

## Implementation Decisions

### 1. Single-Binary Topology, Runtime Home & Daemon Lifecycle

- **Single Native Binary**: Build a Rust (Edition 2024) Cargo workspace compiling into a single executable `swarmoo` for Windows, Linux, and macOS, with all runtime assets embedded via `include_bytes!` (`JetBrainsMono-Regular.ttf`, `JetBrainsMono-Bold.ttf`, zlib-compressed BGRA8 JRPG sprite atlas, pre-gzipped Remote Web SPA assets, built-in prompt templates, and CLI state-detection TOML manifests). The binary must start cleanly from `CWD=/` with zero relative-path assumptions.
- **CLI Subcommand Contract**:
  - `swarmoo`: Launch Desktop GUI; attach to running Daemon over Local IPC or silently spawn it. Closing the GUI leaves the Daemon resident by default (tray/status-bar exposes stop/open controls).
  - `swarmoo tui`: Launch lightweight `ratatui`+`crossterm` TUI attached to the Daemon.
  - `swarmoo daemon [run|stop|status|install-service|uninstall-service]`: Explicit background daemon lifecycle and OS service registration (`launchd`, `systemd`, Windows Task Scheduler).
  - `swarmoo mcp`: Run minimal stdio MCP server (7 focused tools, within the 5–8 tool cap) backed by Local IPC to the Daemon.
  - `swarmoo inbox | bb | chat | status | msg`: Zero-intrusion CLI collaboration subcommands auto-reading `SWARMOO_HOME`, `SWARMOO_BOT_ID`, and `SWARMOO_PROJECT_ID` (`msg` serves as shorthand for directed Inbox/Chat posting without introducing a new entity; `status` also accepts lightweight CLI lifecycle hook state reports).
  - `swarmoo __shim <tool> [args...]` *(hidden internal entrypoint)*: Invoked by generated cross-platform wrapper scripts in `~/.swarmoo/shims/<bot_id>/` to evaluate guarded commands over Local IPC before executing the real binary from `SWARMOO_REAL_PATH`.
- **Unified Runtime Directory (`~/.swarmoo/`, overridable by `SWARMOO_HOME`)**: Houses `config.toml`, `swarmoo.db`, `daemon.sock` (Unix `0600` UDS; Windows Named Pipe), `daemon.pid`, `prompts/`, `templates/`, `profiles/<bot_id>/`, `shims/<bot_id>/`, `worktrees/<project>/<slug>/`, `backups/`, and daily-rotated `logs/`.
- **Anti-Sleep & Zero Unsolicited Egress**: Acquire OS sleep inhibition (`caffeinate`, `systemd-inhibit`, `SetThreadExecutionState`) whenever at least one Bot or Sleepytoken job is active, releasing when idle. The Daemon makes zero outbound network calls unless Remote Access is explicitly started or the optional custom OpenAI-compatible LLM API is configured.

### 2. Strict 6-Entity Domain Model, Priority Semantics & 10-State FSM

- **Strict 6-Entity Boundary**: `Bot`, `Project`, `Chat`, `Inbox`, `Blackboard`, and `Scheduler`. Do not add parallel task-board or group-chat entities: Kanban is a structured view over `blackboard_tasks`, and per-task Swarm discussions are Chat channels (`swarm:<task_id>`) alongside `main`.
- **Decision-Encoding Core Types** *(derived from settled PRD/Architecture contracts)*:

```rust
pub enum BotRole { Human, Admin, Worker, Reviewer }

pub enum BotRole { Human, Admin, Planner, Worker, Reviewer }

pub enum BotState {
    Idle, Thinking, Coding, Running, Communicating,
    Reviewing, WaitingHuman, Done, Error, Sleeping,
}

pub enum SafetyMode { Tiered, Yolo }

pub enum ModelSlot { Planner, Coder, Reviewer, AutomationSummarizer }

pub const PRIORITY_HUMAN: i32 = 100;
pub const PRIORITY_ADMIN: i32 = 50;
pub const PRIORITY_WORKER: i32 = 10;
```

- **Human Super-Bot Preemption**:
  - Human inputs from Chat, Inbox, or quick command bar enqueue at `PRIORITY_HUMAN (100)`.
  - **Soft-Preempt**: The Scheduler pauses lower-priority event dispatch to the targeted Bot and injects the Human instruction as soon as the Bot leaves transient atomic execution or becomes input-ready.
  - **Hard Interrupt**: Direct PTY input (`0x03` / `Ctrl+C`) bypasses the event queue and writes immediately to the Bot's PTY handle.
  - **Chat Routing**: Un-mentioned Human messages in Project Chat target the Project's resident Admin Bot; explicit `@<bot>` mentions route directly to the named Bot at `PRIORITY_HUMAN`.
- **Anti-Theater Topology & Unified 4-Role Bot Creation**:
  - Default Project topology is **1 resident Admin Bot + role-specialized Bots (`Planner`, `Worker`, `Reviewer`)**, with ephemeral task-scoped `Worker` Bots torn down upon acceptance.
  - Multi-role collaboration patterns (Plan & Delegate, Lead + Sidekick, Executor + Advisor) emerge directly from standard Bot creation defaults (`Admin`/`Planner` -> `ModelSlot::Planner`, full profile, primary repo; `Planner`/`Reviewer` -> read-only; `Worker` -> `ModelSlot::Coder`, bare profile, isolated worktree; `Reviewer` -> `ModelSlot::Reviewer`, bare profile) coordinated uniformly over Scheduler + Blackboard + Inbox.

### 3. Storage Module, Atomic CAS Blackboard & Durable Event Queue

- **Single SQLite WAL + `group_commit` Actor**: Store all state in `~/.swarmoo/swarmoo.db` (`rusqlite` bundled + `FTS5`). Route all writes through a single `group_commit` writer actor (inspired by `agent-relay`) that batches concurrent commits, paired with a read-only WAL connection pool so GUI/TUI reads never block on writes.
- **Decision-Encoding Schema & CAS Contract** *(derived from settled Architecture contracts)*:

```sql
-- Core entities & state tables (decision-rich columns only)
projects(id, name, primary_repo_path, readonly_repos_json, safety_mode, jrpg_theme, template_source, config_json /* per-Project 4-slot tiering & Sleepytoken toggles/sources */)
bots(id, project_id, nickname, avatar_id, engine, role, model_slot, safety_mode /* nullable per-Bot override */, account_profile, mcp_enabled, state, worktree_path, bare_profile)
chat_messages(id, project_id, channel_id /* 'main' | 'swarm:<task_id>' */, sender_bot_id, priority, content, created_at)
inbox_items(id, scope /* 'user'|'bot' */, target_bot_id, project_id, category /* decision|approval|blocker|deliverable|request|error|wake */, status, payload_json, pow_evidence_json, priority, created_at)
blackboard_entries(namespace /* 'project:<id>'|'swarm:<id>'|'bot:<id>' */, key, version, value_json, updated_by, updated_at, PRIMARY KEY(namespace, key))
blackboard_tasks(id, project_id, swarm_id, title, deps_json, assignee_bot_id, reviewer_bot_id, branch, status, pow_status, pow_evidence_json, review_rounds)
event_queue(id, dedup_key UNIQUE, kind, target_bot_id, priority, payload_json, attempts, next_retry_at, status /* pending|processing|done|dead */, created_at)
memory_entries(id, project_id, tier /* hot|warm|cold */, ref_key, content, created_at) + memory_fts(FTS5)
cost_ledger(id, project_id, bot_id, role, engine, model_slot, duration_ms, turns, est_usage_json, reason, created_at)

-- Atomic CAS Blackboard write (0 rows affected => conflict, return current version + value to caller)
UPDATE blackboard_entries
SET value_json = ?1, version = version + 1, updated_by = ?2, updated_at = ?3
WHERE namespace = ?4 AND key = ?5 AND version = ?6;
```

- **Server-Issued Canonical Keys & Queue Semantics**: The Daemon issues canonical Blackboard task/swarm keys (inspired by `swarmx`). The Scheduler consumes `event_queue` ordered by `(priority DESC, created_at ASC)`, enforces `dedup_key` idempotency, applies exponential backoff on transient failures, and recovers in-flight `processing` items cleanly on Daemon restart.

### 4. CLI Adapter, Bare Profile Isolation & Hybrid State/Delivery Engine

- **Tiered Engine Support**:
  - **Tier-1**: `Claude Code`, `Codex`, `AGY` — full Bare Profile flags, OSC/screen + lightweight hook state detection, precise quota probes, native sandbox flags, Sleepytoken default-eligible.
  - **Tier-2**: `OpenCode`, `Pi`, `dsh-tui` — generic PTY adapter, isolated env home, `swarmoo` CLI subcommands, `PATH`/git shim gate, log regex rate-limit matching, external fail-closed stop hook.
- **Bare Profile Contract** (Workers default ON; Admin configurable; isolated under `~/.swarmoo/profiles/<bot_id>/`; every spawned Bot PTY explicitly exports `SWARMOO_HOME`, `SWARMOO_BOT_ID`, `SWARMOO_PROJECT_ID`, and `SWARMOO_REAL_PATH` so `swarmoo` CLI/MCP/shims resolve the Daemon socket even when Tier-2 overrides `HOME`; native OAuth logins preserved via whitelisted auth files/env only — zero token parsing or storage; **all CLI-native multi-agent/Swarm features explicitly disabled**):
  - **Claude Code**: `--strict-mcp-config` (empty or `swarmoo mcp` only), `--disable-slash-commands`, `--setting-sources ""`, `CLAUDE_CODE_DISABLE_AUTO_MEMORY=1`, whitelisted login state, native sub-agent spawning disabled.
  - **Codex**: isolated `CODEX_HOME` containing only whitelisted `auth.json` + minimal `config.toml`; pass `--ignore-user-config --ignore-rules -c project_doc_max_bytes=0 --disable multi_agent --disable plugins --disable skills --disable memories`.
  - **AGY**: isolated config environment retaining login state and native sandbox flags while disabling unrelated extensions and native `/swarm`.
  - **Tier-2 (`OpenCode`, `Pi`, `dsh-tui`)**: isolated `HOME`/config directory carrying whitelisted login credentials and excluding user extension/plugin directories.
- **Minimal MCP Surface (`swarmoo mcp`)**: Strictly 5–8 focused tools (`bb_get`, `bb_cas_set`, `bb_search`, `inbox_send`, `inbox_ack`, `chat_post`, `task_submit_pow`) proxying over Local IPC; omitted unless enabled for the Bot.
- **Hybrid State Detection & Safe PTY Delivery**:
  - Combine `swarmoo-vt` screen snapshots, OSC sequences/titles, compiled-in TOML screen manifests (fusing `dorat` and `herdr` patterns), and optional lightweight CLI lifecycle hooks to normalize into the 10-state `BotState`.
  - Before injecting any queued prompt into a PTY, verify the Bot is not in `WaitingHuman`; wrap payloads in bracketed paste and wait **300ms** before transmitting Enter (`\r`) to prevent ConPTY burst truncation and prompt collisions.

### 5. Worktree Isolation, `workspace.yaml` & Dual-Layer Security Gate

- **Git Worktree Manager**: Derive per-task/Worker Git Worktree creation, branch reuse, `LC_ALL=C` output normalization, Windows dirty checks, and crash recovery from `3rd/herdr`. Keep the primary repository clean/read-only for Admin viewing. Always pass `-c core.fsmonitor=false -c core.hooksPath=/dev/null` on Git invocations inside managed Worktrees to neutralize untrusted repo hooks.
- **Declarative `workspace.yaml` Contract**:

```yaml
env_files: [".env.local"]          # injected read-only / copied into worktree
readonly_mounts: ["config/dev.json"]
cache_links: ["node_modules", "target"]  # CoW clone or symlink cache reuse
write_allowlist: ["src/**", "tests/**", "docs/**"]
```

- **Forced Process-Tree Cleanup**: On Worker teardown, kill the entire child OS process tree — Unix `SIGHUP` to `-pgid` with short grace then `SIGKILL`; Windows Job Object (`TerminateJobObject`) + ConPTY close — eliminating orphan dev servers and watchers.
- **Tiered Gate, Optional YOLO & `PATH`/git Shim**:
  - In `Tiered` mode: in-Worktree reads, edits, builds, tests, and local `git commit` auto-proceed; `git push`, merges into the main branch, `git reset --hard`, destructive deletes targeting paths outside the Worktree, and external side-effect commands are intercepted.
  - **Dual-Layer Enforcement**: Combine Tier-1 native sandbox/deny flags (`workspace-write`, or strict `read-only` for `Reviewer` and `Memory Compactor` sessions) with a per-Bot shim directory (`~/.swarmoo/shims/<bot_id>/`) prepended to `PATH` across **all 6 CLIs**, paired with `SWARMOO_REAL_PATH` carrying the shim-stripped original `PATH` to prevent recursion. Each wrapper script delegates to `swarmoo __shim <tool> [args...]`: read-only sessions (`Reviewer` / `Memory Compactor`) immediately deny mutating commands; in `Tiered` mode, guarded commands (and `git commit` touching paths outside `workspace.yaml` `write_allowlist`, also re-verified on `TaskSubmitPow` via `git status --porcelain` / `git diff --name-only`, while `readonly_mounts` carry read-only file permissions) notify the Daemon over Local IPC, file a high-priority `approval` item in Global User Inbox, block until human approval (or exit non-zero on rejection), and once allowed execute the real binary from `SWARMOO_REAL_PATH` (automatically prepending `-c core.fsmonitor=false -c core.hooksPath=/dev/null` on `git`).
  - In `Yolo` mode (per-Project or per-Bot): shim/gate skips routine approval holds, while interactive CLI prompts (`WaitingHuman`) and circuit-breaker faults still escalate to Global User Inbox.

### 6. PoW Delivery Gate, Heterogeneous Cross-Review & Circuit Breaker

- **Proof-of-Work Gate**: Transitioning a `blackboard_tasks` item to `Ready for Review` or `Done` fails validation unless accompanied by a structured `pow_evidence_json` containing executed build/test commands, exit codes, concise stdout/stderr summary, and `git diff --stat`.
- **Heterogeneous Read-Only Cross-Review**:
  - Reviewer Bot must use a different engine/model from the Coder when available and runs in strictly read-only mode (no file-write tools, read-only Worktree view).
  - Every blocking finding must include `file:line` and concrete reproduction reasoning.
  - Blocking findings trigger **at most 1 automatic rework round** back to the Coder; if the subsequent review still blocks, the Daemon escalates the task + diff + PoW + review findings directly to Global User Inbox.
- **Hard Circuit Breaker**: Track consecutive identical error fingerprints, turn count, task budget, and progress timestamps per Bot in the Scheduler. On **3 consecutive identical errors**, turn/budget limit, or stall timeout, freeze the Bot (`BotState::Error`), persist a diagnostic snapshot, log to `cost_ledger`, and emit a high-priority `blocker` item to Global User Inbox.

### 7. Quota Probing, Cost Optimization, Hot Handoff, Reset Hook & Sleepytoken

- **Daemon-Unified Quota Probes** (reusing `3rd/sleepytoken` strategies; single Daemon polling loop avoids N× client disk scans):
  - Codex: parse recent `.jsonl`/`.zst` session `rate_limits` (5h + weekly windows).
  - Claude Code: parse recent session error tails and recovery timestamps.
  - AGY: invoke `agy usage --json` (5h + weekly windows).
  - Tier-2: runtime PTY log rate-limit pattern matching + configurable external fail-closed `[stops.<engine>]` hook commands.
- **4-Slot Mandatory Model Tiering**: Enforce distinct `Planner`, `Coder`, `Reviewer`, and `Automation/Summarizer` model slots per Project/global config. `Automation/Summarizer` defaults to cheap models; dispatching flagship models requires explicit policy opt-in. Polling, status transitions, and routing execute 100% deterministically in Rust (0 idle LLM tokens).
- **Hot Handoff Failover**: Support multiple config-dir accounts per engine (e.g., multiple `CLAUDE_CONFIG_DIR` / `CODEX_HOME` profiles) and cross-engine fallback pools. When an active Bot hits a rate limit or breaches `reserve_percent`, the Scheduler triggers a checkpoint commit on the Worktree branch, generates structured `handoff.md`, tears down the throttled Bot, and spawns the next cost-ranked fallback Bot onto the exact same Worktree branch.
- **Pluggable Reset-Card Hook**: Expose a declarative config hook per CLI/account (`command`, `args`, `trigger_remaining_pct`, `trigger_window`, `cooldown_secs`) to run user-supplied quota reset/renewal scripts — zero hardcoded private vendor endpoints.
- **Optional Custom OpenAI-Compatible API**: Zero API keys required by default (summarization/compaction/picking delegate to cheap CLI Bots). Settings expose an optional OpenAI-compatible base URL/model/key entry strictly for users opting into accelerated background summarization.
- **Opt-In Sleepytoken Engine**:
  - Disabled by default; configured per Project/engine with explicit idea source toggles (Swarmoo sessions, Markdown/Obsidian directories, repo `TODO`/`ROADMAP`/`IDEAS.md`, `gh` Issues).
  - Mandatory `ideas::redact` pipeline scrubs API keys, tokens, passwords, and sensitive emails prior to Picker evaluation.
  - Triggers only when `time_to_reset <= 2h` (configurable) AND `remaining_pct >= 20%` (configurable).
  - Cheap Picker selects unimplemented ideas; default execution allows **Tier-1 native-sandbox engines only** (overridable in settings) inside an isolated `sleepytoken/<date>-<idea>` Worktree branch; completes with PoW report into Global User Inbox (never auto-pushes outside `Yolo`).

### 8. Three-Tier Memory & Anti-Context-Rot

- **Hot Tier (`<=1.5K` tokens)**: Built deterministically on Bot spawn or context rotation from Project hard constraints, active Blackboard key pointers, and the Bot's role card. Raw chat history is strictly excluded.
- **Warm Tier (On-Demand)**: SQLite FTS5 `memory_entries`, namespaced CAS `blackboard_entries`, and in-repo truth docs (`SPEC`, `ADR`, `NOTES`), fetched selectively via `swarmoo bb` or minimal MCP tools.
- **Cold Tier (Archive)**: Complete `chat_messages`, audit trails, and finished Worker transcripts, recalled only as bounded snippets on explicit search.
- **Anti-Rot Controls**:
  - Automated/scheduled jobs run in short-lived isolated sub-sessions and commit concise summaries only.
  - Context rotation triggers at ~60% estimated context budget or milestone completion: runs a **read-only, zero-write-tools** compaction pass to emit structured `handoff.md` (goals, verified progress, remaining tasks, key paths), restarts the Bot's PTY cleanly, and injects `handoff.md`.

### 9. Terminal Engine, Remote Access (No SSH), GUI, TUI & Interactive JRPG Map

- **Extracted `dorat` VT & PTY Stack (with Zig-less Host Fallback & Unified PTY Byte Stream)**: Extract `ghostty-vt-sys`, `swarmoo-vt` (exposing `Terminal`, `RenderFrame`, `RenderRow`, `RenderCell`, `KeyEncoder`, `MouseEncoder`, `encode_paste`, `format_plain_active_screen`), and `swarmoo-pty` (including Windows Job Object tree teardown and bundled `conpty.dll`/`OpenConsole.exe` with system ConPTY fallback). When a prebuilt `libghostty-vt` static archive (or `zig` build) is present, `swarmoo-vt` links it statically; when absent on Zig-less build/test hosts, `ghostty-vt-sys` never panics and `swarmoo-vt` transparently compiles an embedded pure-Rust `vte` ring-grid backend satisfying the identical public interface and `<50ms` 10k-line viewport contract. The Daemon maintains each Bot's authoritative `Terminal` and streams bounded VT replay snapshots + raw output deltas over Local IPC and Remote WebSocket (`xterm.js` consumes bytes directly; Desktop GUI and TUI feed a local `Terminal` replica and render `RenderFrame`).
- **Extracted `dorat` Remote Access (Strictly NO SSH)**: Extract the pure-Rust Cloudflare Quick Tunnel (`quinn` QUIC + Cap'n Proto wire protocol, zero `cloudflared`), loopback HTTP/WS server, Ed25519-signed bookmark announcements, and LAN HTTP/WS direct mode. **Strip all SSH / `russh` tunnel code and dependencies.** Remote access defaults to OFF, toggles with one click, enforces password/cookie auth, and serves a pre-gzipped embedded Web SPA combining `xterm.js` PTY control with a Global Inbox approval drawer over the same binary WebSocket channel.
- **Desktop GUI (`eframe` + `wgpu`)**: Renders embedded `JetBrainsMono` (with system CJK/Emoji fallback), custom `egui` terminal canvas directly consuming `swarmoo-vt::RenderFrame` (glyphs, cursor, selection, IME composition, virtualized 10k-line scrollback `<50ms`, zero WebView), full management views (Projects, Bots, Templates, Chat/Swarm channels, Global User Inbox, Blackboard Kanban, Prompts, Quota/Ledger, Remote toggle), EN/ZH i18n, and per-Project interactive JRPG pixel map.
- **Build-Time Embedded Interactive JRPG Sprites**: Pre-baked at build time (zero runtime image generation) as a zlib-compressed BGRA8 sprite atlas embedded via `include_bytes!`, covering Human Super-Bot + Bot avatars across all 10 `BotState` animations, flying message bubble particles, and 3 themes (`Heroes vs. Demon Lord / 勇者打魔王`, `Office Simulator / 办公室模拟`, `Classroom / 上课教室`). Hit-testing binds Bot clicks to PTY/detail focus and flying bubble clicks to the exact Chat thread or Inbox item.
- **Lightweight TUI (`ratatui` + `crossterm`)**: Attaches to Daemon IPC, renders `swarmoo-vt` cells, supports mouse clicks/scrolling and keyboard shortcuts for switching and directly operating Bot PTYs, plus EN/ZH i18n. Does not duplicate Desktop GUI management screens or the JRPG map.

### 10. Prompts (Lauren Tan Potato Method), ZIP Snapshot Safety & Sanitized Project Templates

- **Prompt Registry**: Built-in templates (`Admin`, `Planner`, `Worker`, `Reviewer`, `Sleepytoken Picker`, `Memory Compactor`) stored as Markdown + YAML frontmatter and authored under Lauren Tan's 4-step `poteto-method`: (1) restate goals/deliverables/boundaries before acting, (2) set high-bar goals without micromanagement, (3) demand proof-of-work and adversarial verification ("try to break it"), and (4) distill repeated soft rules into deterministic lint/CI/`workspace.yaml` gates while pruning stale docs.
- **Prompt Backup & Rollback**: User edits persist under `~/.swarmoo/prompts/`; every role supports one-click reset to built-in default. Export produces a single `prompts.zip`; any overwrite import **must** first create `~/.swarmoo/backups/prompts-<timestamp>.zip` atomically and expose one-click rollback.
- **Sanitized Project Templates**: One-click export packages Bot role configs, model tiering preferences, custom prompt overrides, Blackboard initial key conventions, `workspace.yaml` template, and JRPG theme into a portable ZIP/YAML archive. A mandatory sanitization validator strips or rejects absolute host paths, `.env` contents, secret/key regex matches, chat histories, and account identifiers prior to writing the archive.

---

## Testing Decisions

### What Makes a Good Test

- **Behavior over implementation**: Assert observable state transitions, persisted SQLite rows, Git Worktree commits/branches, PTY byte streams, IPC/HTTP responses, and rendered frame grids — never private structs, internal helper functions, or mocked database queries.
- **Deterministic and self-contained**: Every automated test runs offline with an isolated temporary `SWARMOO_HOME` and temporary Git repository, requiring zero real Coding CLI subscriptions, zero API keys, and zero live Cloudflare tunnels.
- **Real boundaries where OS semantics matter**: Use real SQLite WAL, real Git CLI/Worktrees, real PTYs, and real `PATH`/git shims whenever durability, concurrency, signal delivery, or command interception is the behavior under test.

### Minimal High-Level Test Seams

To minimize seam proliferation, Swarmoo concentrates verification at **three high-level boundaries** — preferring one primary end-to-end daemon seam and reusing `3rd/dorat`'s existing tunnel seam:

1. **Primary Seam — Daemon IPC Harness (`DaemonHarness` over Local IPC + Real SQLite WAL + Real Temp Git Repo)**:
   - Drives the full Daemon (Scheduler, `group_commit` store, Blackboard CAS, Chat/Inbox routing, unified 4-role Bot creation, PoW/review gate, circuit breaker, 3-tier memory, prompt/template manager, cost ledger, Hot Handoff, Sleepytoken) through its real IPC command/event protocol.
   - Replaces only **three narrow external edges** at the bottom of the Daemon for deterministic speed:
     - *Fake CLI / Scripted PTY Edge*: lightweight deterministic script or fake transport emitting controlled OSC/screen output, tool commands, and error patterns.
     - *Clock & Quota Fixture Edge*: injectable clock + synthetic `.jsonl`/`.zst` rate-limit files, fake `agy usage --json` output, and local fixture stop/reset-card scripts.
     - *Existing `TunnelBackend` Seam (reused from `3rd/dorat`)*: `spawn_quick_tunnel_with_backend` exercises Remote Access startup/shutdown, cookie auth, WebSocket PTY frames, and Remote Global Inbox approval/rejection end-to-end over loopback without touching Cloudflare's network.

2. **OS & Single-Binary Black-Box Seam (`swarmoo` binary + real `swarmoo-pty` + real `PATH`/git shim)**:
   - Runs the compiled `swarmoo` binary from `CWD=/` with an isolated `SWARMOO_HOME` to verify zero relative-path assumptions and embedded assets.
   - Exercises real `swarmoo` CLI subcommands (`inbox`, `bb`, `chat`, `status`, `msg`) and `swarmoo mcp` stdio JSON-RPC round-trips against a live test Daemon.
   - Exercises real OS PTY semantics: Bare Profile argv/env generation, `Ctrl+C` (`0x03`) hard interrupt, `WaitingHuman` guard + 300ms bracketed paste, `PATH`/git shim runtime interception pausing `git push`/`git reset --hard` until Inbox approval/rejection, and Unix `-pgid` / Windows Job Object orphan child process cleanup.

3. **Presentation & Rendering Contract Seam (`swarmoo-vt::RenderFrame` + JRPG Hit-Test + `ratatui::TestBackend`)**:
   - Feeds real VT sequences into `swarmoo-vt` and asserts `RenderFrame` grid cells, cursor state, selection, and virtualized 10k-line scrollback latency (`<50ms`).
   - Tests JRPG state-to-sprite mapping across all 10 `BotState` values and 3 themes, plus deterministic click hit-testing (Bot click -> PTY focus target; flying bubble click -> exact Chat/Inbox ID).
   - Tests TUI PTY switching and keyboard/mouse input routing via `ratatui::TestBackend` without brittle GUI screenshot diffs.

### Modules Tested & Required Behavioral Verification

- **Storage & Blackboard (`swarmoo-store`) via Primary Seam**: Concurrent CAS writes verifying version increment on winner and conflict + latest snapshot on loser; `group_commit` durability under burst writes; FTS5 Warm memory recall; `event_queue` `dedup_key` idempotency, backoff retry, and seamless recovery across Daemon restart.
- **Scheduler, Human Preemption & Anti-Theater (`swarmoo-daemon`) via Primary Seam**: Priority ordering (`Human 100 > Admin 50 > Worker 10`); Human soft-preemption delaying lower-priority dispatch; un-mentioned Chat -> Admin vs. `@Bot` direct routing; unified 4-role (`Admin`/`Planner`/`Worker`/`Reviewer`) Bot defaults and ephemeral Worker teardown on acceptance.
- **PoW Gate, Cross-Review & Circuit Breaker (`swarmoo-daemon`) via Primary Seam**: Rejection of `Done`/`Ready for Review` lacking PoW evidence; heterogeneous read-only reviewer rejecting findings without `file:line`; strict cap of 1 auto-rework round before Global User Inbox escalation; 3 consecutive identical errors / turn cap / timeout freezing Bot to `Error` with snapshot + Inbox `blocker`.
- **CLI Adapter, Bare Profile & Worktree Gate (`swarmoo-cli-adapter`, `swarmoo-worktree`) via Black-Box Seam**: Exact Bare Profile argv/env disabling native multi-agent and user extensions for Tier-1/Tier-2 while keeping auth paths untouched; `workspace.yaml` `.env`/cache-link/allowlist enforcement; `-c core.fsmonitor=false -c core.hooksPath=/dev/null` hook blocking; `Tiered` vs. `Yolo` `PATH`/git shim pause/approve/reject; orphan background child process killed on Worktree teardown.
- **Quota, Hot Handoff, Reset Hook & Sleepytoken (`swarmoo-quota`) via Primary Seam**: Fixture probing for Codex/Claude/AGY/Tier-2 + fail-closed stop hook; 4-slot tiering rejecting unapproved flagship automation; Hot Handoff checkpoint commit + `handoff.md` continuity onto same Worktree branch; reset-card hook trigger & cooldown; Sleepytoken OFF-by-default, `ideas::redact` scrubbing secrets, `<=2h` & `>=20%` trigger boundary, Tier-1 default filter, `sleepytoken/<date>-<idea>` branch delivery with PoW and no auto-push.
- **3-Tier Memory (`swarmoo-memory`) via Primary Seam**: Hot injection strictly `<=1.5K` tokens with zero chat log leakage; ~60% rotation running read-only compaction into `handoff.md` and resetting PTY cleanly.
- **Prompts & Templates (`swarmoo-prompts`) via Primary Seam**: Default prompt reset; ZIP export/import verifying mandatory pre-overwrite backup under `backups/prompts-<timestamp>.zip` and exact rollback restoration; Project Template sanitizer rejecting host paths, `.env` values, secret patterns, chat logs, and account IDs.
- **Remote Access & UI (`swarmoo-tunnel`, `swarmoo-daemon`, `swarmoo-gui`, `swarmoo-tui`) via Existing `TunnelBackend` & Presentation Seams**: Remote OFF by default; cookie auth rejection/acceptance; WebSocket PTY + Global Inbox approval round-trip; zero SSH symbols/dependencies; `RenderFrame` 10k-line `<50ms` virtualization; JRPG hit-testing; TUI `TestBackend` switching.
- **Zero-Egress Verification**: Integration check asserting zero outbound network attempts during full local lifecycle when Remote Access and custom LLM API are disabled.

### Prior Art in Vendored Reference Crates

- **`3rd/dorat`**: `TunnelBackend` / `spawn_quick_tunnel_with_backend` deterministic tunnel tests, `dorat-vt` snapshot and `RenderFrame` tests, and `dorat-pty` exit-drain / process-group kill tests.
- **`3rd/herdr`**: Temporary real Git repository Worktree lifecycle tests and TOML screen-manifest pattern tests.
- **`3rd/agent-relay`**: `group_commit` SQLite concurrency tests and UDS/Named Pipe IPC round-trip tests.
- **`3rd/sleepytoken`**: Fixture-based `.jsonl`/`.zst` quota parser tests, `ideas::redact` secret-scrubbing tests, and fail-closed stop-hook tests.

---

## Out of Scope

- **SSH Tunneling**: All SSH / `russh` code and dependencies from `3rd/dorat` are excluded.
- **Runtime AI Sprite Generation**: JRPG sprites are pre-generated at build time and embedded statically; no runtime image-generation calls or Nano Banana API integration.
- **CLI-Native Multi-Agent Delegation in Bare Profile**: Claude sub-agents, Codex `multi_agent`, and AGY `/swarm` are explicitly disabled rather than bridged; all multi-Bot swarms run through Swarmoo's Blackboard and Inbox.
- **Credential Storage or Token Proxying**: Swarmoo never reads, parses, refreshes, or stores Coding CLI OAuth tokens or vendor subscription keys.
- **Cloud Accounts, Cloud Sync, Telemetry, or Multi-Tenant RBAC**: Strictly local-first single-user workstation software.
- **Full Management UI in TUI**: TUI is intentionally scoped to lightweight Bot PTY switching and direct terminal operation — Project/Bot/Template management, Chat/Inbox/Blackboard Kanban, Prompts, Quota dashboards, Remote toggles, and JRPG maps live exclusively in the Desktop GUI (with Global Inbox approvals mirrored in Remote Web).
- **Hardcoded Private Quota Reset APIs**: Quota reset/renewal cards are supported strictly through the pluggable user-configured command hook.
- **Phased MVP Splits or Speculative Plugin SDKs**: Full specification is built cohesively without speculative extension points or defensive dead code.

---

## Further Notes

- **Authoritative Sources**: This specification operationalizes all 22 settled decisions from `docs/PRD.md` and `docs/ARCHITECTURE.md`. Vendored repositories under `3rd/` serve as extraction and reference blueprints only; the final Swarmoo workspace carries no runtime dependency on `3rd/`.
- **Embedded Font Assets**: `JetBrainsMono-Regular.ttf` and `JetBrainsMono-Bold.ttf` are already present in the repository's font directory and compiled directly into the single binary alongside build-time-baked JRPG sprite atlases and Remote Web assets.
- **Cross-Platform Release Gate**: CI must build and verify single-binary packaging on `x86_64`/`aarch64` macOS, Linux, and Windows (including Windows `conpty.dll`/`OpenConsole.exe` fallback handling and `CWD=/` startup self-checks).
