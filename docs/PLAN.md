# Swarmoo Vertical-Slice Implementation Plan

> **Status**: Ready for parallel `/tdd` execution (derived from design-locked `docs/SPEC.md` and `docs/ARCHITECTURE.md`; full scope in one pass, zero MVP deferral).
> **Local Tickets**: `.scratch/swarmoo/issues/01-*.md` through `13-*.md` (13 cohesive vertical slices across 4 waves).

---

## 1. Parallel Execution DAG

```mermaid
flowchart LR
    T01["01: Bootstrap & Core<br/>(Wave 0)"]

    subgraph W1A["Wave 1A (6 Parallel)"]
        T02["02: VT & PTY<br/>Substrate"]
        T03["03: Store & 3-Tier<br/>Memory"]
        T04["04: Worktree &<br/>PATH/git Shims"]
        T05["05: Quota, Handoff<br/>& Sleepytoken"]
        T06["06: Prompts, Templates<br/>& 7-Tool MCP"]
        T07["07: Tunnel<br/>(NO SSH)"]
    end

    subgraph W1B["Wave 1B (3 Parallel)"]
        T08["08: CLI Adapter &<br/>10-State Engine"]
        T09["09: ratatui TUI"]
        T10["10: egui GUI &<br/>JRPG Map"]
    end

    T11["11: Daemon Core &<br/>DaemonHarness<br/>(Wave 2A)"]
    T12["12: Remote Access &<br/>Web SPA<br/>(Wave 2B)"]
    T13["13: Single Binary &<br/>Black-Box E2E<br/>(Wave 3)"]

    T01 --> T02 & T03 & T04 & T05 & T06 & T07
    T02 --> T08 & T09 & T10
    T02 & T03 & T04 & T05 & T06 & T08 --> T11
    T07 & T11 --> T12
    T09 & T10 & T12 --> T13
```

---

## 2. Wave Assignments & Disjoint File Ownership

Every ticket within the same parallel wave owns **strictly disjoint files**. No worker after Ticket `01` modifies root `Cargo.toml`, `.gitignore`, `docs/PRD.md`, `docs/SPEC.md`, `docs/ARCHITECTURE.md`, `font/`, or `3rd/`.

| Wave | Ticket | Blocked By | Exclusive Allowed Files | Primary Test Seam(s) |
| :--- | :--- | :--- | :--- | :--- |
| **Wave 0** | `01-workspace-bootstrap-and-core` | None | `.gitignore`, `Cargo.toml`, `Cargo.lock`, `crates/swarmoo-core/**`, pre-wired stub `Cargo.toml`+`src/{lib,main}.rs` for remaining 15 crates | Seam 1 IPC protocol/DTOs, Seam 2 `SwarmooPaths` |
| **Wave 1A** | `02-vt-and-pty-substrate` | `01` | `crates/ghostty-vt-sys/**`, `crates/swarmoo-vt/**`, `crates/swarmoo-pty/**` | Seam 2 PTY/`-pgid`/`Ctrl+C`, Seam 3 `RenderFrame` `<50ms` |
| **Wave 1A** | `03-store-and-three-tier-memory` | `01` | `crates/swarmoo-store/**`, `crates/swarmoo-memory/**` | Seam 1 SQLite WAL/CAS/FTS5/Queue/3-Tier Memory |
| **Wave 1A** | `04-worktree-sandbox-and-shims` | `01` | `crates/swarmoo-worktree/**` | Seam 1/2 real Git Worktree, `workspace.yaml`, shims |
| **Wave 1A** | `05-quota-handoff-and-sleepytoken` | `01` | `crates/swarmoo-quota/**` | Seam 1 fixture probes, tiering, Handoff, Sleepytoken |
| **Wave 1A** | `06-prompts-templates-and-mcp` | `01` | `crates/swarmoo-prompts/**`, `assets/prompts/**`, `crates/swarmoo-mcp/**` | Seam 1 ZIP backup/rollback & sanitizer, Seam 2 MCP |
| **Wave 1A** | `07-tunnel-no-ssh` | `01` | `crates/swarmoo-tunnel/**` | Seam 1 reused `TunnelBackend` (zero SSH) |
| **Wave 1B** | `08-cli-adapter-and-state-engine` | `01`, `02` | `crates/swarmoo-cli-adapter/**`, `assets/manifests/**` | Seam 1/2 Bare Profile, 10-state TOML/OSC, 300ms paste |
| **Wave 1B** | `09-tui-client` | `01`, `02` | `crates/swarmoo-tui/**` | Seam 3 `ratatui::backend::TestBackend` |
| **Wave 1B** | `10-gui-and-interactive-jrpg` | `01`, `02` | `crates/swarmoo-gui/**`, `assets/sprites/**` | Seam 3 `RenderFrame` canvas, JRPG atlas & `hit_test_map` |
| **Wave 2A** | `11-daemon-core-orchestration` | `01`, `02`, `03`, `04`, `05`, `06`, `08` | `crates/swarmoo-daemon/**` (core daemon + `DaemonHarness`, excl. `web/**` & remote) | Seam 1 full `DaemonHarness` (`PtyBackend` + `ProbeEnv`) |
| **Wave 2B** | `12-daemon-remote-and-web-spa` | `07`, `11` | `web/**`, `crates/swarmoo-daemon/Cargo.toml`, `crates/swarmoo-daemon/build.rs`, `crates/swarmoo-daemon/src/remote/**`, `crates/swarmoo-daemon/src/lib.rs`, `crates/swarmoo-daemon/tests/remote_*.rs` | Seam 1 reused `TunnelBackend` + WS PTY/Inbox + auth |
| **Wave 3** | `13-single-binary-and-e2e-verification` | `09`, `10`, `12` | `crates/swarmoo/**` | Seam 2 compiled `swarmoo` `CWD=/`, CLI/MCP/`__shim`/PTY E2E |

**Universal Build Rule (every Rust ticket):** Run `cargo-reclaim . --all --yes` (or `~/.gemini/config/scripts/rust-build.sh`) before every `cargo build`.

---

## 3. Coverage Matrix (100% of `docs/SPEC.md`)

### 3.1 Implementation Decisions (`SPEC.md` §1–§10) & Test Seams

| Spec Section | Topic | Covered by Tickets |
| :--- | :--- | :--- |
| **ID-1** | Single-binary subcommands (`swarmoo`, `tui`, `daemon`, `mcp`, `inbox/bb/chat/status/msg`, `__shim`), `~/.swarmoo/` (`SWARMOO_HOME`), `CWD=/`, OS service install & anti-sleep, zero egress | `01`, `06`, `08`, `10`, `11`, `12`, `13` |
| **ID-2** | Strict 6 core entities, `BotRole` (`Human`/`Admin`/`Planner`/`Worker`/`Reviewer` with role defaults)/`BotState` (10)/`SafetyMode`/`ModelSlot`, Human Super-Bot soft-preempt & `Ctrl+C`, 1 Admin + ephemeral Workers | `01`, `02`, `03`, `10`, `11`, `13` |
| **ID-3** | SQLite WAL `group_commit` Actor + read-only pool, 9 locked tables, atomic CAS Blackboard, server-issued keys, durable priority/dedup `event_queue`, FTS5 escaping | `03`, `11` |
| **ID-4** | Tier-1/Tier-2 CLI adapters, Bare Profile disabling native multi-agent & preserving whitelisted OAuth, explicit `SWARMOO_HOME`/`SWARMOO_REAL_PATH`, 7-tool MCP, OSC+TOML+hook 10-state & 300ms paste | `06`, `08`, `11`, `13` |
| **ID-5** | `herdr`-style Git Worktree isolation, `-c core.fsmonitor=false -c core.hooksPath=/dev/null`, `workspace.yaml` (`env_files`/`readonly_mounts`/`cache_links`/`write_allowlist`), `-pgid`/Job Object cleanup, `Tiered`/`Yolo`/`ReadOnly` + `PATH`/git shim | `02`, `04`, `11`, `13` |
| **ID-6** | Mandatory PoW gate, heterogeneous read-only cross-review (`file:line` + repro, max 1 rework -> Global Inbox), 3-error/turn/stall hard circuit breaker | `03`, `04`, `08`, `11` |
| **ID-7** | Unified `sleepytoken` quota probes, 4-slot model tiering, deterministic zero-token routing, Hot Handoff failover, pluggable reset-card hook, optional OpenAI-compatible API, opt-in Sleepytoken (`ideas::redact`, `<=2h`/`>=20%`, Tier-1 default, `sleepytoken/<date>-<idea>`) | `01`, `05`, `11` |
| **ID-8** | 3-tier memory (`Hot <=1.5K`, `Warm` FTS5+CAS+Repo-as-Truth, `Cold` archive), isolated automation sub-sessions, ~60% read-only compaction -> `handoff.md` | `03`, `04`, `08`, `11` |
| **ID-9** | Extracted `dorat` VT (`ghostty-vt-sys` Zig-less + `vte` fallback) & PTY, pure-Rust CF Quick Tunnel (NO SSH) + Ed25519 + pre-gzipped Web SPA (`xterm.js` + Inbox drawer), `eframe`+`wgpu` GUI + `RenderFrame` canvas + build-time zlib BGRA8 10-state/3-theme interactive JRPG map, `ratatui` TUI, EN/ZH i18n | `01`, `02`, `07`, `09`, `10`, `12`, `13` |
| **ID-10** | Lauren Tan 4-step `poteto-method` prompts (6 roles), `prompts.zip` export/import + mandatory timestamped backup & rollback, sanitized Project Templates | `06`, `10`, `11` |
| **Seam 1** | Primary Seam: `DaemonHarness` (Local IPC + real SQLite WAL + real temp Git repo + `PtyBackend` + `ProbeEnv` + reused `TunnelBackend`) | `01`, `03`, `04`, `05`, `06`, `07`, `11`, `12` |
| **Seam 2** | OS & Single-Binary Black-Box Seam (`swarmoo` binary from `CWD=/`, CLI/MCP/`__shim`, real `swarmoo-pty` `Ctrl+C`/300ms paste/`-pgid`/Job Object) | `01`, `02`, `04`, `06`, `08`, `13` |
| **Seam 3** | Presentation Contract Seam (`swarmoo-vt::RenderFrame` 10k-line `<50ms`, JRPG atlas & `hit_test_map`, `ratatui::backend::TestBackend`) | `02`, `09`, `10` |

### 3.2 User Stories Coverage (`US-1` – `US-62`)

| User Stories | Mapped Tickets |
| :--- | :--- |
| **US-1** Single binary `CWD=/` & embedded assets | `01`, `06`, `08`, `10`, `12`, `13` |
| **US-2** GUI auto-attach / silent Daemon spawn | `01`, `10`, `13` |
| **US-3** Resident Daemon on GUI close, tray/status bar, OS service install | `10`, `11`, `13` |
| **US-4** Unified `~/.swarmoo/` & `SWARMOO_HOME` | `01`, `13` |
| **US-5** OS anti-sleep (`caffeinate`/`systemd-inhibit`/`SetThreadExecutionState`) | `11` |
| **US-6** 1:1 native PTY reusing OAuth without reading/storing credentials | `02`, `08`, `11` |
| **US-7** Zero telemetry, zero cloud account, zero unsolicited egress | `05`, `07`, `11`, `12`, `13` |
| **US-8** EN/ZH i18n in GUI/TUI & localized Bot nickname pools | `01`, `09`, `10` |
| **US-9** Project bound to 1 primary Git repo + read-only ref repos + 1 Admin + Chat + Blackboard | `01`, `03`, `04`, `11` |
| **US-10** Strict 6 core entities (Kanban = Blackboard view, Swarm = Chat sub-topic) | `01`, `03`, `10`, `11` |
| **US-11** Human Super-Bot priority (`100 > 50 > 10`) & soft-preempt | `01`, `03`, `11` |
| **US-12** Direct PTY `Ctrl+C` (`0x03`) hard interrupt | `02`, `09`, `10`, `11`, `13` |
| **US-13** Un-mentioned Chat -> Admin; explicit `@Bot` -> Human priority | `11` |
| **US-14** 1 resident Admin + ephemeral task-scoped Workers | `11` |
| **US-15** Unified 10-state Bot FSM via OSC + TOML manifests + hooks | `01`, `08`, `11` |
| **US-16** Tier-1 deep integration (Claude Code, Codex, AGY) | `05`, `08`, `11` |
| **US-17** Tier-2 generic PTY integration (OpenCode, Pi, dsh-tui) | `04`, `05`, `08`, `11` |
| **US-18** Bare Profile isolation (Workers default ON, Admin optional, whitelisted auth) | `08` |
| **US-19** Bare Profile disables native multi-agent/Swarm; all swarms via Blackboard + Inbox | `08`, `11` |
| **US-20** Zero-intrusion `swarmoo` CLI subcommands auto-reading `SWARMOO_HOME`/`BOT_ID`/`PROJECT_ID` | `01`, `08`, `13` |
| **US-21** Optional minimal 7-tool stdio `swarmoo mcp` | `06`, `08`, `13` |
| **US-22** Durable deduplicated retry `event_queue`, restart recovery, `WaitingHuman` guard, 300ms paste | `03`, `08`, `11`, `13` |
| **US-23** Unified 4-role Bot creation (`Admin`/`Planner`/`Worker`/`Reviewer`) with automatic role defaults | `11` |
| **US-24** Namespaced (`Project`/`Swarm`/`Bot`) CAS Blackboard + server-issued keys | `03`, `11` |
| **US-25** Kanban view over `blackboard_tasks` (DAG deps, assignees, branches, PoW, review rounds) | `03`, `10`, `11` |
| **US-26** Per-task/Worker Git Worktree & branch isolation; primary repo clean/Admin view | `04`, `11` |
| **US-27** Declarative `workspace.yaml` (`env_files`, `readonly_mounts`, `cache_links`, `write_allowlist`) | `04`, `11` |
| **US-28** Forced OS process-tree cleanup (Unix `-pgid` / Windows Job Object) | `02`, `04`, `11`, `13` |
| **US-29** Default `Tiered` gate + `core.fsmonitor=false`/`core.hooksPath=/dev/null` + Inbox approval | `04`, `11`, `13` |
| **US-30** Optional per-Project/Bot `Yolo` mode (still escalates stalls & circuit breakers) | `03`, `04`, `11`, `13` |
| **US-31** Dual-layer `PATH`/git shim (`swarmoo __shim` + `SWARMOO_REAL_PATH`) across all 6 CLIs | `04`, `11`, `13` |
| **US-32** Mandatory PoW delivery payload before `Done`/`Ready for Review` | `03`, `11` |
| **US-33** Heterogeneous read-only cross-review requiring `file:line` + repro | `04`, `08`, `11` |
| **US-34** Max 1 automatic rework round -> Global User Inbox escalation | `11` |
| **US-35** Attention-First Global User Inbox (4 categories, folds Bot chatter) | `03`, `10`, `11`, `12` |
| **US-36** Dedicated Bot Inbox for directed requests/reports/errors/wakes | `03`, `11` |
| **US-37** Desktop GUI direct `RenderFrame` canvas (selection, IME, 10k-line `<50ms`, zero WebView) | `02`, `10` |
| **US-38** Desktop GUI full workspaces (Projects/Bots/Templates/Chat/Inbox/Kanban/Prompts/Quota/Remote) | `10` |
| **US-39** Lightweight `swarmoo tui` (`ratatui`+`crossterm`) mouse & keyboard PTY control | `09`, `13` |
| **US-40** Build-time embedded JRPG pixel map per Project (Human Super-Bot + 10-state animations) | `10` |
| **US-41** 3 selectable JRPG themes (`勇者打魔王`, `办公室模拟`, `上课教室`) | `01`, `10` |
| **US-42** Interactive JRPG map hit-testing (Bot -> PTY focus; flying bubble -> Chat/Inbox) | `10` |
| **US-43** Remote Access OFF by default, pure-Rust CF Quick Tunnel (NO SSH), Ed25519, LAN HTTP/WS | `07`, `12` |
| **US-44** Password/cookie auth on embedded Remote Web SPA (zero cloud account/telemetry) | `12` |
| **US-45** Remote Web SPA `xterm.js` PTY + Global Inbox approval drawer over same binary WS | `12` |
| **US-46** Daemon-unified quota probes (Codex/Claude/AGY/Tier-2 + fail-closed stop hooks) | `05`, `11` |
| **US-47** Real-time `cost_ledger` attribution by Project/Bot/role/model/window | `03`, `10`, `11` |
| **US-48** Mandatory 4-slot model tiering locking background automation cheap & gating flagship | `01`, `05`, `11` |
| **US-49** 100% deterministic Rust polling/state/routing (zero idle LLM tokens) | `05`, `08`, `11` |
| **US-50** Hard circuit breaker (3 consecutive identical errors / turn cap / stall -> `Error` + Inbox `blocker`) | `11` |
| **US-51** Multi-account & cross-engine Hot Handoff checkpoint + `handoff.md` on same Worktree branch | `05`, `11` |
| **US-52** Pluggable reset-card / quota-renewal command hook with trigger & cooldown | `01`, `05`, `11` |
| **US-53** Zero built-in API default + optional custom OpenAI-compatible summarizer API | `01`, `05`, `11` |
| **US-54** Opt-in Sleepytoken OFF by default + per-Project/engine source checkboxes | `01`, `05`, `11` |
| **US-55** Mandatory `ideas::redact` scrubbing API keys/tokens/passwords/emails | `01`, `05` |
| **US-56** Sleepytoken `<=2h` & `>=20%` gate, cheap Picker, Tier-1 default, `sleepytoken/<date>-<idea>`, PoW Inbox | `05`, `11` |
| **US-57** 3-tier memory (`Hot <=1.5K`, `Warm` FTS5+CAS+Repo-as-Truth, `Cold` archive) | `03`, `11` |
| **US-58** Short-lived isolated sub-sessions for automated/scheduled jobs writing summaries only | `03`, `11` |
| **US-59** ~60% / milestone read-only compaction -> `handoff.md` + PTY restart | `03`, `04`, `08`, `11` |
| **US-60** GUI Prompt Manager for 6 roles authored with Lauren Tan 4-step `poteto-method` + reset | `06`, `10`, `11` |
| **US-61** `prompts.zip` export + overwrite import with mandatory timestamped snapshot backup & rollback | `06`, `10`, `11` |
| **US-62** Sanitized Project Template ZIP/YAML export (rejecting paths/`.env`/secrets/chat/account IDs) + apply | `06`, `10`, `11` |
