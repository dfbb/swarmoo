# Swarmoo

[![License: MIT](https://img.shields.io/badge/License-MIT-blue.svg)](LICENSE)
[![Rust](https://img.shields.io/badge/Rust-Edition%202024-orange.svg)](Cargo.toml)

**Swarmoo** is a fast, single-binary, cross-platform Rust orchestration center for local multi-engine Coding CLIs (**Claude Code**, **Codex**, **AGY**, **OpenCode**, **Pi**, and **dsh-tui**).

Each **Bot** runs the native CLI binary inside a real 1:1 PTY hosted by a resident background daemon—preserving your existing OAuth logins, rate limits, and subscription quotas without proxying API keys or storing credentials.

---

## Why Swarmoo

- **Native CLI, Zero Token Scraping**: Runs the real Coding CLI binaries inside managed PTYs. Swarmoo never reads, extracts, or stores your OAuth tokens.
- **Single Self-Contained Binary**: Desktop GUI (`egui` + `wgpu`), lightweight TUI (`ratatui`), resident headless Daemon, CLI subcommands, and a minimal 7-tool stdio MCP server ship in one binary—with fonts, prompts, manifests, pixel sprite atlases, and the offline `xterm.js` Web SPA embedded at build time.
- **Low Total Cost**: Uses your existing CLI subscriptions, 4-slot model tiering, quota probes, automatic Hot Handoff failover across accounts/engines, and opt-in **Sleepytoken** utilization before quota resets.
- **Built for Long-Running Reliability**: Per-task Git Worktrees, Bare Profile isolation, tiered approval shims, SQLite WAL + CAS Blackboard + FTS5 3-tier anti-context-rot memory, Proof-of-Work gates, and anti-token-furnace circuit breakers.
- **Shareable Workflows**: Editable Markdown+YAML prompts with ZIP export/auto-backup rollback and sanitized Project Templates.

---

## Supported Coding CLIs

| Tier | Engines | Integration Depth |
| :--- | :--- | :--- |
| **Tier 1** | **Claude Code**, **Codex**, **AGY (Antigravity)** | Full Bare Profile flags, native read-only/sandbox modes, quota probes, Hot Handoff, embedded TOML 10-state screen manifests, optional lightweight hooks |
| **Tier 2** | **OpenCode**, **Pi**, **dsh-tui** | Generic PTY adapter, isolated `HOME`/`XDG_CONFIG_HOME` Bare Profile, `PATH`/git shim enforcement, TOML 10-state screen manifests |

> All multi-Bot collaboration—even across same-engine Bots—runs through Swarmoo's unified **Blackboard** and **Inbox** (Bare Profile disables native CLI multi-agent modes so cost tracking, safety gates, and observability stay unified).

---

## Architecture

```text
+-------------------------------------------------------------------+
|                        swarmoo (single binary)                    |
|                                                                   |
|  +-----------------------+  +-----------------------+  +-------+  |
|  | Desktop GUI (egui)    |  | TUI (ratatui)         |  |  CLI  |  |
|  | Full control + JRPG   |  | Fast PTY switch/input |  | & MCP |  |
|  +-----------+-----------+  +-----------+-----------+  +---+---+  |
|              |     Local IPC (UDS 0600 / Named Pipe)       |      |
|  +-----------+---------------------------------------------+---+  |
|  |                     Resident Background Daemon               |  |
|  |                                                              |  |
|  |  [Chat]  [Inbox]  [Blackboard (CAS)]  [SQLite WAL + FTS5]    |  |
|  |  [Scheduler + Durable Event Queue]    [Quota / Sleepytoken]  |  |
|  |  [Optional Remote Access: Pure-Rust CF Tunnel + xterm.js]    |  |
|  |                                                              |  |
|  |  +-----------+   +-----------+   +-----------+               |  |
|  |  | PTY + CLI |   | PTY + CLI |   | PTY + CLI |   ...         |  |
|  |  | (Worktree)|   | (Worktree)|   | (Worktree)|               |  |
|  |  +-----------+   +-----------+   +-----------+               |  |
|  +--------------------------------------------------------------+  |
+-------------------------------------------------------------------+
```

### Six Core Entities

Swarmoo keeps its domain model intentionally small:

1. **Bot** — A persistent identity bound 1:1 to a PTY running a native CLI, with a 10-state FSM (`Idle`, `Thinking`, `Coding`, `Running`, `Communicating`, `Reviewing`, `WaitingHuman`, `Done`, `Error`, `Sleeping`). The **Human** operates as the highest-priority Super-Bot (`Human > Admin > Worker`) with soft-preempt scheduling and instant `Ctrl+C` (`0x03`) hard break.
2. **Project** — A collaboration workspace anchored to one primary Git repository, with 1 resident Admin Bot and ephemeral per-task Worktree Workers.
3. **Chat** — Shared project discussion stream (`main` channel plus `swarm:<task_id>` task threads).
4. **Inbox** — Directed actionable events (`User Inbox` surfaces strictly attention-first items: approvals, blockers, deliverables, and escalations; `Bot Inbox` routes Bot-to-Bot wakes).
5. **Blackboard** — Persistent, key-versioned Compare-And-Swap (CAS) shared state scoped by `project:<id>`, `swarm:<id>`, and `bot:<id>` (Kanban is a view over Blackboard tasks).
6. **Scheduler** — Single-owner lifecycle, priority event queue (persistent, deduplicated, crash-recoverable), circuit-breaker, and wake coordinator.

---

## Key Features

- **Workspace & Sandbox Isolation**: Per-task Git Worktrees (`LC_ALL=C`), declarative `workspace.yaml` (`env_files`, `readonly_mounts`, `cache_links`, `write_allowlist`), neutralized repo Git hooks (`core.fsmonitor=false`, `core.hooksPath=/dev/null`), and hidden `swarmoo __shim` `PATH` wrappers with Tiered Approval (auto inside worktree; `git push`, main merges, destructive commands, and external network writes hold for Global Inbox approval), per-Project/Bot YOLO override, and read-only session enforcement.
- **Anti-Fragile Orchestration**: Unified 4-role Bot creation (`Admin`, `Planner`, `Worker`, `Reviewer`) with automatic role defaults (`model_slot`, `bare_profile`, read-only permissions, and worktree isolation), Proof-of-Work submission gates (`write_allowlist` diff + test evidence), heterogeneous read-only Reviewer cross-checks (max 1 automatic rework before escalating to the user), and anti-token-furnace circuit breakers (freeze on repeated identical errors, turn cap, or stall timeout).
- **3-Tier Anti-Context-Rot Memory**: SQLite WAL (`rusqlite` bundled + coalescing `group_commit` writer actor) + FTS5 indexing across **Hot** (`<=1,500` tokens), **Warm** (FTS5 + Blackboard + repo `SPEC`/`ADR`/`NOTES`), and **Cold** tiers, with automatic ~60% context rotation via `handoff.md`.
- **Quota Monitoring & Sleepytoken**: Probes Codex (`.jsonl`/`.zst`), Claude logs, and `agy usage --json`; supports fail-closed `[stops.<engine>]` hooks, pluggable reset-card command hooks, 4-slot model tiering (preventing flagship spend on background summarizers), Hot Handoff failover, and opt-in Sleepytoken (`<=2h` to reset and `>=20%` remaining) with secret redaction and isolated `sleepytoken/<date>-<idea>` branches.
- **Interactive JRPG Visualization & Bilingual UI**: Desktop GUI (`egui` + `wgpu`, zero GTK/WebView) renders live `swarmoo-vt` terminal frames (`<50ms` over 10k-line scrollback), EN/ZH localization with localized Bot nickname pools, and an interactive pixel-art Bot map with 3 themes (**Hero vs. Demon King**, **Office Sim**, **Classroom**) where clicking Bots focuses their PTY and clicking message bubbles jumps to Chat/Inbox.
- **Optional Zero-SSH Remote Access**: Off by default (zero background egress). When enabled with a password, starts a pure-Rust Cloudflare Quick Tunnel (`quinn` + `rustls`, zero `cloudflared`, zero SSH) with Ed25519-signed bookmark announcements and an embedded, pre-gzipped `xterm.js` Web SPA supporting live binary WebSocket PTY I/O and Global Inbox approval actions.

---

## Quick Start

### Prerequisites

- **Rust** toolchain supporting Edition 2024 (`cargo` / `rustc`)
- **Git**
- At least one installed and authenticated Coding CLI (`claude`, `codex`, `agy`, `opencode`, `pi`, or `dsh-tui`)
- *(Optional)* Prebuilt `libghostty-vt.a` via `SWARMOO_GHOSTTY_VT_LIB_DIR`; when absent, `swarmoo-vt` automatically compiles its pure-Rust `vte` ring-grid backend with zero C/Zig setup required.

### Build & Test

```bash
# Build the single binary and workspace
cargo build --release -p swarmoo

# Run the full offline test suite across all 16 crates
cargo test --workspace
```

The compiled binary is at `target/release/swarmoo` (or `target/release/swarmoo.exe` on Windows).

### Usage

```bash
# Launch the full desktop GUI (auto-starts the resident daemon if needed)
swarmoo

# Launch the lightweight terminal UI for fast PTY switching and direct input
swarmoo tui

# Manage the resident headless background daemon
swarmoo daemon run
swarmoo daemon status
swarmoo daemon stop
swarmoo daemon install-service
swarmoo daemon uninstall-service

# Run the minimal 7-tool stdio MCP server (bb_get, bb_cas_set, bb_search,
# inbox_send, inbox_ack, chat_post, task_submit_pow)
swarmoo mcp

# Structured CLI subcommands for Bots and scripts
swarmoo status
swarmoo status --report thinking --bot <bot_id>
swarmoo msg "@Bob please check the failing test"
swarmoo chat post --content "Architecture decision locked" --channel main
swarmoo chat list --limit 50
swarmoo bb get --namespace project:<id> --key architecture
swarmoo bb set --namespace project:<id> --key architecture --expected-version 0 --value '{"decision":"B"}'
swarmoo bb search --query "architecture"
swarmoo inbox list --scope user
swarmoo inbox send --scope bot --category request --target-bot <bot_id> --payload '{"msg":"help"}'
swarmoo inbox resolve --id <item_id> --approve
```

---

## Workspace Layout

Swarmoo is organized as an acyclic 16-crate Rust workspace:

| Crate | Responsibility |
| :--- | :--- |
| `crates/swarmoo` | Single-binary CLI entrypoint (`gui`, `tui`, `daemon`, `mcp`, `inbox`/`bb`/`chat`/`msg`/`status`, hidden `__shim`) + Black-Box E2E suite |
| `crates/swarmoo-core` | 6-entity domain DTOs/enums, `SwarmooPaths`, `Config`, secret redaction, EN/ZH i18n, Local IPC wire protocol & client |
| `crates/ghostty-vt-sys` | Optional static `libghostty-vt` FFI probe (`has_lib=1|0`, never panics without Zig) |
| `crates/swarmoo-vt` | Terminal emulator (`RenderFrame`, OSC parser, `KeyEncoder`/`MouseEncoder`, pure-Rust `vte` fallback) |
| `crates/swarmoo-pty` | Cross-platform PTY substrate (Unix `openpty` + `-pgid` reaping; Windows ConPTY + Job Objects) |
| `crates/swarmoo-store` | SQLite WAL (`rusqlite` bundled), `group_commit` writer actor, CAS Blackboard, FTS5, durable Event Queue, Cost Ledger |
| `crates/swarmoo-memory` | 3-tier Anti-Context-Rot memory (`Hot`/`Warm`/`Cold`) & ~60% `handoff.md` context rotation |
| `crates/swarmoo-worktree` | Git Worktree lifecycle, `workspace.yaml` bootstrap, `write_allowlist` diff check, `PATH`/git shims, safety policy |
| `crates/swarmoo-cli-adapter` | Bare Profile builders, embedded 6-engine TOML screen manifests, 10-state FSM detector, 300ms delayed PTY delivery |
| `crates/swarmoo-quota` | Codex/Claude/AGY quota probes, fail-closed stop hooks, 4-slot cost tiering, Hot Handoff, reset-card hooks, Sleepytoken, optional OpenAI-compatible summarizer |
| `crates/swarmoo-prompts` | Embedded Markdown+YAML role prompts, ZIP export/overwrite-import with automatic backup rollback, sanitized Project Templates |
| `crates/swarmoo-mcp` | Minimal 7-tool stdio JSON-RPC MCP server over Local IPC |
| `crates/swarmoo-tunnel` | `#![forbid(unsafe_code)]` pure-Rust Cloudflare Quick Tunnel (`quinn` + `rustls`) & Ed25519 bookmark announcements (zero SSH) |
| `crates/swarmoo-daemon` | Headless orchestration server, Scheduler, unified 4-role Bot creation, PoW/Reviewer gate, circuit breakers, anti-sleep, OS services, embedded `xterm.js` Remote Web SPA |
| `crates/swarmoo-tui` | `ratatui` + `crossterm` lightweight PTY switcher client |
| `crates/swarmoo-gui` | `egui` + `wgpu` desktop GUI, embedded fonts, build-time zlib BGRA8 JRPG sprite atlas, interactive canvas |

---

## Local Data Directory

By default, Swarmoo stores all local state under `~/.swarmoo/` (override with the `SWARMOO_HOME` environment variable):

```text
~/.swarmoo/
├── config.toml          # Global configuration (tiering, safety, remote, Sleepytoken)
├── swarmoo.db           # SQLite WAL database (entities, Blackboard CAS, Event Queue, FTS5, Cost Ledger)
├── daemon.sock          # Local IPC socket (0600 on Unix; named pipe on Windows)
├── prompts/             # User prompt overrides
├── templates/           # Exported / imported Project Templates
├── profiles/<bot_id>/   # Bare Profile directories (auth symlinks only; zero token copies)
├── shims/<bot_id>/      # Per-Bot PATH/git safety shims
├── worktrees/           # Isolated per-task Git Worktrees
├── backups/             # Automatic ZIP backups before prompt imports
└── logs/                # Daemon and session logs
```

---

## Documentation

- [Product Requirements (PRD)](docs/PRD.md)
- [Technical Specification](docs/SPEC.md)
- [System Architecture](docs/ARCHITECTURE.md)
- [Implementation Plan](docs/PLAN.md)

---

## License

Licensed under the [MIT License](LICENSE).
