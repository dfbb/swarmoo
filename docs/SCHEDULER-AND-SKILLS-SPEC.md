# Swarmoo Deterministic Scheduler & Unified Capability Library Specification

- **Status**: Approved Clean-Break Architecture & Implementation Specification
- **Baseline Commit**: `3d46969` (`main`)
- **Governing ADRs**: [ADR-0001](adr/0001-pure-rust-vte-terminal.md), [ADR-0002](adr/0002-deterministic-scheduler-and-risk-lanes.md), [ADR-0003](adr/0003-dual-track-pty-bot-and-headless-worker.md), [ADR-0004](adr/0004-unified-filesystem-prompt-skill-scenario-library.md)
- **Domain Vocabulary**: [`GLOSSARY.md`](../GLOSSARY.md)

This document specifies the clean-break redesign of Swarmoo's deterministic **Scheduler**, dual-track **Bot** / **Worker** runtime, and unified filesystem-first **Capability Library** (**Prompt** + **Skill** + **Scenario**). Every **module**, **interface**, **seam**, and **adapter** below is designed for high **depth** (substantial behavior behind a compact interface), caller **leverage**, maintainer **locality**, and deterministic headless verification through its public interface.

---

## Section 1: Crate & Deep-Module Map

### 1.1 Workspace Crate Layout

`crates/swarmoo-prompts` is deleted and replaced by `crates/swarmoo-capabilities`, which unifies **Prompt**, **Skill**, and **Scenario** asset resolution, 4-layer deterministic merging, append-only version snapshots, external `SKILL.md` directory import, and project template archiving behind one **interface**.

```text
Cargo.toml                              # Workspace members: replace swarmoo-prompts -> swarmoo-capabilities
assets/
  prompts/                              # Embedded built-in Prompts (<id>.md with YAML frontmatter)
    admin.md                            # Optional resident Admin Bot role card
    planner.md                          # Read-only architecture & DAG spec planner
    worker.md                           # Task-scoped coding Worker (AGY swarm + orca-flow discipline)
    reviewer.md                         # Lane B read-only heterogeneous Specialist Reviewer
    final_reviewer.md                   # Lane C read-only high-bar Final Reviewer & Race Judge
    sleepytoken_picker.md               # Background Sleepytoken candidate selector
    memory_compactor.md                 # Hot Handoff summarizer
  skills/                               # Embedded built-in Skills (<id>/SKILL.md + optional references/)
    check-changed/SKILL.md              # Scoped verification & dependent-caller audit
    deslop/SKILL.md                     # Pre-review AI slop & speculative-abstraction cleanup
    tdd-seam/SKILL.md                   # Interface-first red-green-refactor workflow
    adversarial-review/SKILL.md         # Structured BLOCKER (file:line) vs NIT review discipline
  scenarios/                            # Embedded built-in Scenarios (<id>.yaml)
    bugfix-fast.yaml                    # Fast lane + check-changed
    feature-standard.yaml               # Standard lane + tdd-seam + check-changed + deslop
    critical-full.yaml                  # Full lane + spec requirement + adversarial audit

crates/
  swarmoo-core/
    src/
      domain.rs                         # Canonical domain records (BotRole without Human, RiskLane, WorkerRunRecord, etc.)
      ipc.rs                            # Unified IpcRequest / IpcResponse / IpcEvent frames (absorbs direct list/filter ops)
      ops.rs                            # Thin RequestContext defaults resolver (replaces duplicate 15-variant CollabOp)
      paths.rs                          # Adds skills_dir(), scenarios_dir(), bundles_dir(), versions_dir(), worker_logs_dir()
      config.rs                         # Adds hot_token_budget & scheduler defaults
  swarmoo-store/
    src/
      schema.rs                         # SCHEMA_VERSION = 2 + deterministic migrate_v1_to_v2 DDL
      records.rs                        # Row mappers for tasks v2, worker_runs, scope_leases, capability_bindings, skill_telemetry
      capabilities.rs                   # SQLite capability_bindings, skill_script_trust, skill_telemetry CRUD
      scheduler_store.rs                # Atomic DAG promotion, ScopeLease persistence, WorkerRun transitions
      lib.rs                            # SwarmooStore public interface
  swarmoo-capabilities/                 # NEW: replaces crates/swarmoo-prompts (depends ONLY on swarmoo-core; zero swarmoo-store dep)
    src/
      lib.rs                            # Pure synchronous CapabilityLibrary deep module interface
      asset.rs                          # Frontmatter parser, validator & stripper for Prompt, Skill, Scenario
      merge.rs                          # Deterministic 4-layer merge engine + SHA-256 resolved_bundle_hash pinning
      version.rs                        # Append-only content snapshot store (.versions/<kind>/<id>/v<N>/) & rollback
      import.rs                         # External SKILL.md folder importer + scripts_tree_sha256 computation
      builtins.rs                       # Compile-time embedded assets/{prompts,skills,scenarios}
      template.rs                       # Project template zip export/import (migrated from swarmoo-prompts)
  swarmoo-memory/
    src/
      lib.rs                            # 5-priority token-budgeted Hot Memory compiler with reserved on_demand index slice
      rotation.rs                       # Resident PTY Bot context rotation & Hot Handoff builder
  swarmoo-cli-adapter/
    src/
      profile.rs                        # Interactive Track-1 PTY LaunchPlan builder + Bare Profile isolation
      headless.rs                       # NEW: Track-2 WorkerLaunchPlan builder (claude/codex/agy) + NDJSON StreamEventParser
      detector.rs                       # Track-1 PTY StateDetector & PromptTracker (never used on Track-2 Workers)
  swarmoo-daemon/
    src/
      core.rs                           # NEW: Thin DaemonCore facade (<450 LOC, replaces 3,707-line engine.rs)
      scheduler.rs                      # NEW: Deterministic Scheduler (DAG, Risk Lanes A/B/C, Race, EngineRouter, Adjudication)
      lease.rs                          # NEW: ScopeLeaseTable (logical scope + canonical path/glob overlap locking)
      worker_runner.rs                  # NEW: WorkerBackend seam + NativeWorkerBackend + ScriptedWorkerBackend + WorkerLogProjector
      ratchet.rs                        # NEW: RatchetRunner seam + RatchetExecutor + untrusted Skill script guard
      bot_hub.rs                        # NEW: Track-1 Resident PTY Bot lifecycle (extracted from engine.rs)
      bot_session.rs                    # Track-1 PTY turn delivery & rotation (stdout error-regex circuit breaker deleted)
      collab.rs                         # NEW: Chat @mention doorbell router, Inbox priority routing, Blackboard CAS
      server.rs                         # Event-driven tokio::select! over scheduler_notify + 3s maintenance timer + IPC socket
      debug_api.rs                      # Loopback HTTP/1.1 Web Debug API (127.0.0.1:7788) synced with GUI & docs/api.md
      harness.rs                        # Deterministic multi-adapter integration harness (ScriptedWorkerBackend + ScriptedPtyBackend)
  swarmoo-mcp/
    src/lib.rs                          # Stdio MCP tools (adds skill_list, skill_read; updates task_create, task_review, task_list)
  swarmoo/
    src/main.rs                         # CLI (adds skill, prompt, scenario, capability, worker subcommands; extends task)
  swarmoo-gui/
    src/
      controller.rs                     # SettingsSubTab::Capabilities, Chip bindings, Effective Context Preview, Kanban runs/adjudication
      app.rs                            # egui views for Settings -> Capabilities & Kanban Risk Lanes / Worker Terminal / Race diff
  swarmoo-tui/
    src/lib.rs                          # Read-only Worker Run terminal stream support alongside resident PTY Bots
```

### 1.2 Clean-Break Deletion List

Every item below fails the **deletion test** (shallow duplication) or violates [ADR-0002](adr/0002-deterministic-scheduler-and-risk-lanes.md)–[ADR-0004](adr/0004-unified-filesystem-prompt-skill-scenario-library.md) and must be deleted outright rather than shimmed:

1. **`crates/swarmoo-prompts/**` (entire crate)**: Replaced by `crates/swarmoo-capabilities`. Fixed 6-role `BUILTIN_ROLES` restriction (`crates/swarmoo-prompts/src/lib.rs:19-83`) is deleted so custom **Prompts**, **Skills**, and **Scenarios** are first-class citizens.
2. **`BotRole::Human` (`crates/swarmoo-core/src/domain.rs:14`)**: Deleted from `BotRole`. The **Human Super-Bot** is represented strictly by `ActorId::Human` (`sender_id == "human"`) carrying `PRIORITY_HUMAN = 100`, preventing phantom human rows in `bots`.
3. **Duplicate `CollabOp` & `PostFilter` (`crates/swarmoo-core/src/ops.rs:19-465`)**: The 15-variant `CollabOp` enum mirroring `IpcRequest` and client-side `PostFilter` over full `WorkspaceSnapshot` payloads are deleted. `IpcRequest` natively supports filtered list queries (`ProjectList`, `BotList`, `TaskList`, `WorkerRunList`, `InboxList`), and `ops.rs` shrinks to a ~90-line `RequestContext` helper resolving `SWARMOO_PROJECT_ID` / `SWARMOO_BOT_ID` / `"human"` defaults directly into `IpcRequest`.
4. **Monolithic `crates/swarmoo-daemon/src/engine.rs` (3,707 lines)**: Deleted after extracting `core.rs`, `scheduler.rs`, `lease.rs`, `worker_runner.rs`, `ratchet.rs`, `bot_hub.rs`, and `collab.rs`.
5. **Mandatory Auto-Spawned `Admin Bot` (`upsert_project_and_ensure_admin` in `engine.rs`)**: `ProjectUpsert` never auto-spawns a resident PTY `Admin Bot`. Users may optionally spawn a resident **Bot** using the `admin` or `planner` **Prompt** when interactive orchestration is desired.
6. **100ms Blind SQLite Polling Loop (`crates/swarmoo-daemon/src/server.rs:71-79`)**: Replaced by `tokio::sync::Notify` (`DaemonCore::scheduler_notify()`) triggered on state mutations plus a low-frequency `3s` maintenance timer for quota checks, lease expiry, and idle PTY **Bot** rotation.
7. **Naive Stdout `error:` Circuit Breaker (`extract_error_fingerprint` in `crates/swarmoo-daemon/src/bot_session.rs` & `engine.rs`)**: Deleted. Resident PTY **Bots** rely on process exit status, explicit hook reports, and `RateLimitMatcher`; headless **Workers** rely on structured NDJSON turn verdicts and subprocess exit codes.

### 1.3 Deep Modules, Seams & Two-Adapter Discipline

Per `codebase-design`, every external **seam** must have at least two concrete **adapters** (production + deterministic test double) so callers and tests cross the exact same **interface**:

| Deep Module | Compact Interface | Hidden Implementation Depth | Production Adapter | Deterministic Test Adapter |
| --- | --- | --- | --- | --- |
| `CapabilityLibrary` (`swarmoo-capabilities`) | `resolve_bundle`, `read_skill_file`, `save_asset`, `import_skill_dir`, `rollback_asset`, `list_assets` | 3-tier filesystem lookup (`project > global > builtin`), in-memory token search, YAML frontmatter validation/stripping, 4-layer set/scalar merge, pre-run `.swarmoo/ratchets.yaml` freezing & SHA-256 immutable bundle snapshotting, symlink-safe external import, append-only `@vN` history | Pure filesystem + embedded builtins (`swarmoo-core` only; zero SQLite coupling) | Tempdir filesystem + embedded builtins (synchronous, `<1ms`, zero DB setup) |
| `Scheduler` (`swarmoo-daemon/src/scheduler.rs`) | `upsert_task`, `submit_pow`, `submit_review`, `adjudicate_finding`, `on_worker_event`, `on_inbox_resolved`, `dispatch_ready` | Kahn DAG cycle rejection, `Blocked -> Pending` cascade, `ScopeLeaseTable` path-glob conflict detection, Lane A/B/C state machines, 2-worktree `Race` lifecycle, heterogeneous engine selection, 2-round rework cap | Wired to `NativeWorkerBackend`, `NativeRatchetRunner`, `OsCliProbe` | Wired to `ScriptedWorkerBackend`, `ScriptedRatchetRunner`, `StaticCliProbe` |
| `WorkerBackend` (`swarmoo-daemon/src/worker_runner.rs`) | `spawn(WorkerLaunchPlan) -> Result<Box<dyn WorkerHandle>>` (`next_event`, `cancel`) | Headless CLI argv/env materialization, `setpgid`/`killpg` & Windows Job Object process-group isolation, line-buffered NDJSON `StreamEventParser`, `cli_session_id` extraction, ANSI **Client Terminal** projection | `NativeWorkerBackend` (`tokio::process::Command`) | `ScriptedWorkerBackend` (deterministic scripted `WorkerStreamEvent` streams, resume assertion, simulated workspace edits) |
| `RatchetRunner` (`swarmoo-daemon/src/ratchet.rs`) | `run_ratchet(RatchetExecReq) -> RatchetResult` | Untrusted `scripts/` SHA-256 check, working-tree isolation, timeout enforcement, process-group kill on timeout, pre/post `check_write_allowlist` diff check | `NativeRatchetRunner` (`tokio::process::Command`) | `ScriptedRatchetRunner` (deterministic exit codes, simulated timeouts, command capture) |
| `CliInventoryProbe` (`swarmoo-daemon/src/scheduler.rs`) | `installed_engines() -> BTreeSet<EngineKind>` | `PATH` binary resolution + `CliCapabilities::supports_headless` check + cached TTL refresh | `OsCliProbe` | `StaticCliProbe` (simulates 1-engine, 2-engine, and 3-engine hosts deterministically) |
| `PtyBackend` (`swarmoo-daemon/src/pty_backend.rs`) | `spawn(PtySpawnOpts) -> io::Result<Box<dyn PtySession>>` | OS pseudo-terminal allocation, reader/writer async channels, resize ioctl | `NativePtyBackend` | `ScriptedPtyBackend` (existing Track-1 resident **Bot** test adapter) |

**Deletion Test Verification**:
- Deleting `CapabilityLibrary` would force `Scheduler`, `BotHub`, `debug_api`, `swarmoo-mcp`, and `swarmoo-gui` to each re-implement 3-directory precedence, YAML frontmatter stripping, 4-layer skill set algebra, and bundle hash pinning.
- Deleting `Scheduler` or `WorkerBackend` would scatter DAG unlocking, **Scope Lease** collision checks, NDJSON parsing across 3 CLI dialects, and process-group teardown across IPC handlers and HTTP routes.

---

## Section 2: Exact Data Models & SQLite Schema

### 2.1 Domain & Capability Rust Types (`crates/swarmoo-core/src/domain.rs`)

```rust
/// Resident Bot or Worker role. `BotRole::Human` is removed in clean break;
/// human actions use `sender_id = "human"` with `PRIORITY_HUMAN = 100`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BotRole {
    Admin,
    Planner,
    Worker,
    Reviewer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RiskLane {
    Fast,     // Lane A: Worker + Daemon Ratchets, 0 independent review
    #[default]
    Standard, // Lane B: Worker + Ratchets + 1 heterogeneous Specialist Reviewer (max 1 rework)
    Full,     // Lane C: Spec required + optional 2-worktree Race + 1 Final Reviewer
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskExecutionMode {
    #[default]
    Single,
    Race, // Valid only with RiskLane::Full on a Git repository
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskStatus {
    Blocked,        // Waiting on unmet DAG deps or missing Lane C spec / human confirmation
    Pending,        // All deps Done; eligible for ScopeLease acquisition & Worker dispatch
    InProgress,     // Active Implementer or Race candidate WorkerRun(s) executing
    Ratcheting,     // Daemon executing trusted Ratchets & write_allowlist checks
    ReadyForReview, // Ratchets passed; awaiting heterogeneous Reviewer dispatch
    Reviewing,      // Read-only SpecialistReviewer or FinalReviewer executing
    Rework,         // Accepted BLOCKER(s) queued for session-resumed Worker rework (round < 2)
    RaceJudging,    // Both Race candidates completed Ratchets; FinalReviewer selecting winner
    Done,           // Completed, merged/verified, ScopeLease released, downstream DAG notified
    Escalated,      // Hit 2-round review cap, Ratchet repair cap, or explicit blocker -> User Inbox
}

// --- Unified Capability Library Models ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityKind {
    Prompt,
    Skill,
    Scenario,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetLayer {
    Builtin,
    Global,
    Project,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillActivationMode {
    Always,
    #[default]
    OnDemand,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "version")]
pub enum VersionPin {
    #[default]
    Latest,
    Pinned(u32), // @vN
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct PromptFrontmatter {
    pub id: Option<String>,
    pub display_name: Option<String>,
    pub summary: Option<String>,
    pub model_slot: Option<ModelSlot>,
    pub read_only: bool,
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PromptAsset {
    pub id: String,
    pub layer: AssetLayer,
    pub version: u32,
    pub content_sha256: String,
    pub frontmatter: PromptFrontmatter,
    pub raw_markdown: String,
    pub stripped_body: String, // Injected into Hot Memory (never contains raw YAML frontmatter)
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SkillFrontmatter {
    pub name: String,
    pub description: String, // Required 1-line summary used in on_demand Hot Memory index
    pub default_mode: SkillActivationMode,
    pub allowed_tools: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillScriptTrust {
    #[default]
    Untrusted,
    Trusted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillAsset {
    pub id: String,
    pub layer: AssetLayer,
    pub version: u32,
    pub content_sha256: String,
    pub frontmatter: SkillFrontmatter,
    pub raw_markdown: String,
    pub stripped_body: String,
    pub references: Vec<String>, // Relative paths under references/
    pub scripts: Vec<String>,    // Relative paths under scripts/
    pub script_trust: SkillScriptTrust,
    pub hit_count: u64,
    pub last_used_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RatchetSpec {
    pub id: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default = "default_ratchet_timeout_secs")]
    pub timeout_secs: u64, // Default: 300
    #[serde(default)]
    pub working_subdir: Option<String>,
}

pub const fn default_ratchet_timeout_secs() -> u64 {
    300
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillBindingEntry {
    pub skill_id: String,
    pub op: BindOp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "op")]
pub enum BindOp {
    Add {
        mode: SkillActivationMode,
        #[serde(default)]
        version: VersionPin,
    },
    Disable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScenarioAsset {
    pub id: String,
    pub layer: AssetLayer,
    pub version: u32,
    pub content_sha256: String,
    pub display_name: String,
    pub description: String,
    pub default_lane: RiskLane,
    pub prompt_override: Option<String>,
    pub prompt_version: VersionPin,
    pub skills: Vec<SkillBindingEntry>,
    pub ratchets: Vec<RatchetSpec>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityVersionRecord {
    pub kind: CapabilityKind,
    pub id: String,
    pub layer: AssetLayer,
    pub version: u32,
    pub content_sha256: String,
    pub created_at: i64,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "scope_kind", content = "scope_id")]
pub enum BindingScope {
    Global,
    Project(String),
    Role(BotRole),
    Bot(String),
    Task(String),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapabilityBinding {
    pub id: String,
    #[serde(default)]
    pub project_id: String, // "" (empty string) for Global / Global-Role scope; non-empty project ID otherwise
    pub scope: BindingScope,
    pub prompt_override: Option<String>,
    pub prompt_version: VersionPin,
    pub scenarios: Vec<String>,
    pub skill_ops: Vec<SkillBindingEntry>,
    pub updated_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedSkillEntry {
    pub id: String,
    pub layer: AssetLayer,
    pub version: u32,
    pub mode: SkillActivationMode,
    pub description: String,
    pub stripped_body: String,
    pub root_dir: Option<PathBuf>, // None for embedded-only builtins without unpacked scripts
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EnforcedRunPolicy {
    pub model_slot: ModelSlot,
    pub read_only: bool,
    pub allowed_swarmoo_tools: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolvedCapabilityBundle {
    pub bundle_hash: String, // Deterministic SHA-256 of canonical JSON payload
    pub prompt_id: String,
    pub prompt_version: u32,
    pub prompt_layer: AssetLayer,
    pub prompt_body: String,
    pub always_skills: Vec<ResolvedSkillEntry>,
    pub on_demand_skills: Vec<ResolvedSkillEntry>,
    pub effective_lane: RiskLane,
    pub ratchets: Vec<RatchetSpec>,
    pub policy: EnforcedRunPolicy,
}

// --- Scheduler, Review, Lease & Worker Run Models ---

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewSeverity {
    Blocker, // Must provide file, line >= 1, and fault/repro rationale; blocks Done unless Dropped
    Nit,     // Informational; recorded on task, NEVER blocks Done or triggers Rework
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingAdjudication {
    Accept,
    Drop,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewFinding {
    pub severity: ReviewSeverity,
    pub file: Option<String>, // Required non-empty when severity == Blocker
    pub line: Option<u32>,    // Required >= 1 when severity == Blocker
    pub rationale: String,    // Required non-empty fault/repro explanation
    pub adjudication: Option<FindingAdjudication>,
    pub adjudication_note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewReport {
    pub round: u32,
    pub reviewer_run_id: String,
    pub reviewer_engine: EngineKind,
    pub is_final_audit: bool,
    pub winner_candidate: Option<String>, // For Lane C Race ("a" | "b")
    pub approved: bool,
    pub summary: String,
    pub findings: Vec<ReviewFinding>,
    pub created_at: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RatchetResult {
    pub ratchet_id: String,
    pub command: String,
    pub exit_code: i32,
    pub timed_out: bool,
    pub duration_ms: u64,
    pub summary: String,
    pub verified_by_daemon: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BlackboardTask {
    pub id: String,
    pub project_id: String,
    pub swarm_id: Option<String>,
    pub title: String,
    pub description: String,
    pub deps: Vec<String>,
    pub lane: RiskLane,
    pub execution_mode: TaskExecutionMode,
    pub scope: String,                // Logical concurrency scope (default: "repo-root" or derived)
    pub write_allowlist: Vec<String>, // Relative path prefixes or globs locked by ScopeLease
    pub scenarios: Vec<String>,
    pub prompt_override: Option<String>,
    pub skill_ops: Vec<SkillBindingEntry>,
    pub ratchets: Vec<RatchetSpec>,
    pub spec_key: Option<String>,     // Required Blackboard key when lane == RiskLane::Full
    pub race_engines: Vec<EngineKind>,
    pub active_run_ids: Vec<String>,
    pub winner_run_id: Option<String>,
    pub resolved_bundle_hash: Option<String>,
    pub assignee_bot_id: Option<String>, // Optional only if assigned to a resident PTY Bot
    pub branch: Option<String>,
    pub status: TaskStatus,
    pub pow_status: Option<String>,
    pub pow_evidence_json: Option<String>,
    pub review_rounds: u32,
    pub ratchet_attempts: u32,
    pub review_reports: Vec<ReviewReport>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerRunRole {
    Implementer,
    SpecialistReviewer,
    FinalReviewer,
    RaceCandidateA,
    RaceCandidateB,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WorkerRunStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
    TimedOut,
    RateLimited,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerRunRecord {
    pub id: String, // e.g. "run-<uuid>"
    pub project_id: String,
    pub task_id: String,
    pub parent_run_id: Option<String>,
    pub attempt: u32,
    pub role: WorkerRunRole,
    pub engine: EngineKind,
    pub model: Option<String>,
    pub effort: Option<String>,
    pub cli_session_id: Option<String>, // Captured from stream-json for native rework resume
    pub worktree_path: PathBuf,
    pub branch: Option<String>,
    pub bundle_hash: String,
    pub read_only: bool,
    pub status: WorkerRunStatus,
    pub exit_code: Option<i32>,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub fallback_warning: Option<String>, // Set on single-engine host Lane B fallback
    pub error_summary: Option<String>,
    pub started_at: i64,
    pub finished_at: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScopeLeaseRecord {
    pub lease_id: String,
    pub project_id: String,
    pub task_id: String,
    pub holder_run_id: String,
    pub scope: String,
    pub write_allowlist: Vec<String>,
    pub acquired_at: i64,
}
```

`PowEvidence` (`crates/swarmoo-core/src/domain.rs:334`) gains `#[serde(default)] pub ratchets: Vec<RatchetResult>` so Worker-reported `commands` and Daemon-verified `ratchets` are stored distinctly without breaking JSON deserialization of older records.

### 2.2 SQLite Schema `v2` & Migration (`crates/swarmoo-store/src/schema.rs`)

`SCHEMA_VERSION` bumps from `1` to `2` (`PRAGMA user_version = 2;`).

```sql
-- Extended columns on blackboard_tasks (clean-break v2 DDL; migrated via ALTER TABLE on v1 DBs)
CREATE TABLE IF NOT EXISTS blackboard_tasks (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    swarm_id TEXT,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    deps_json TEXT NOT NULL,
    lane TEXT NOT NULL DEFAULT 'standard',
    execution_mode TEXT NOT NULL DEFAULT 'single',
    scope TEXT NOT NULL DEFAULT 'repo-root',
    write_allowlist_json TEXT NOT NULL DEFAULT '[]',
    scenarios_json TEXT NOT NULL DEFAULT '[]',
    prompt_override TEXT,
    skill_ops_json TEXT NOT NULL DEFAULT '[]',
    ratchets_json TEXT NOT NULL DEFAULT '[]',
    spec_key TEXT,
    race_engines_json TEXT NOT NULL DEFAULT '[]',
    active_run_ids_json TEXT NOT NULL DEFAULT '[]',
    winner_run_id TEXT,
    resolved_bundle_hash TEXT,
    assignee_bot_id TEXT,
    branch TEXT,
    status TEXT NOT NULL,
    pow_status TEXT,
    pow_evidence_json TEXT,
    review_rounds INTEGER NOT NULL DEFAULT 0,
    ratchet_attempts INTEGER NOT NULL DEFAULT 0,
    review_reports_json TEXT NOT NULL DEFAULT '[]'
);
CREATE INDEX IF NOT EXISTS idx_tasks_project_status ON blackboard_tasks(project_id, status);

-- Headless task-scoped Worker Run lifecycle & native CLI session tracking
CREATE TABLE IF NOT EXISTS worker_runs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    task_id TEXT NOT NULL,
    parent_run_id TEXT,
    attempt INTEGER NOT NULL,
    role TEXT NOT NULL,
    engine TEXT NOT NULL,
    model TEXT,
    effort TEXT,
    cli_session_id TEXT,
    worktree_path TEXT NOT NULL,
    branch TEXT,
    bundle_hash TEXT NOT NULL,
    read_only INTEGER NOT NULL,
    status TEXT NOT NULL,
    exit_code INTEGER,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    fallback_warning TEXT,
    error_summary TEXT,
    started_at INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_worker_runs_task ON worker_runs(task_id, started_at);
CREATE INDEX IF NOT EXISTS idx_worker_runs_project_status ON worker_runs(project_id, status);

-- Deterministic Scope & Path Leases (survives daemon restarts; reconciled on boot)
CREATE TABLE IF NOT EXISTS scope_leases (
    lease_id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    task_id TEXT NOT NULL UNIQUE,
    holder_run_id TEXT NOT NULL,
    scope TEXT NOT NULL,
    write_allowlist_json TEXT NOT NULL,
    acquired_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_scope_leases_project ON scope_leases(project_id);

-- 4-Layer Capability Bindings (Global / Project / Role / Bot / Task)
-- Note: project_id uses NOT NULL DEFAULT '' ("" for global scope) because SQLite
-- treats NULLs as distinct inside UNIQUE constraints.
CREATE TABLE IF NOT EXISTS capability_bindings (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL DEFAULT '',
    scope_kind TEXT NOT NULL,
    scope_id TEXT NOT NULL,
    prompt_override TEXT,
    prompt_version_json TEXT NOT NULL,
    scenarios_json TEXT NOT NULL,
    skill_ops_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    UNIQUE(project_id, scope_kind, scope_id)
);
CREATE INDEX IF NOT EXISTS idx_cap_bindings_lookup ON capability_bindings(project_id, scope_kind, scope_id);

-- Explicit Human Trust Ledger for Skill scripts/ SHA-256 digests
CREATE TABLE IF NOT EXISTS skill_script_trust (
    skill_id TEXT NOT NULL,
    layer TEXT NOT NULL,
    scripts_tree_sha256 TEXT NOT NULL,
    trusted INTEGER NOT NULL DEFAULT 0,
    updated_by TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (skill_id, layer)
);

-- Progressive-disclosure on_demand Skill hit telemetry
CREATE TABLE IF NOT EXISTS skill_telemetry (
    skill_id TEXT PRIMARY KEY,
    hit_count INTEGER NOT NULL DEFAULT 0,
    last_used_at INTEGER,
    last_caller_id TEXT
);
```

**Deterministic `v1 -> v2` Migration Rules (`SwarmooStore::open`)**:
1. Inspect `PRAGMA user_version`. If `0` (fresh DB), execute full `INIT_SQL` (`user_version = 2`).
2. If `1`, run a single `IMMEDIATE` transaction:
   - Execute `ALTER TABLE blackboard_tasks ADD COLUMN ...` for each new column with its exact `DEFAULT` (leaving any legacy `v1` `reviewer_bot_id` column unread).
   - Execute `DELETE FROM bots WHERE role = 'human';` so no invalid `BotRole::Human` row remains.
   - Create `worker_runs`, `scope_leases`, `capability_bindings`, `skill_script_trust`, and `skill_telemetry`.
   - Set `PRAGMA user_version = 2;`.
3. On Daemon startup, reconcile interrupted state: any `worker_runs` still marked `running` or `queued` from a prior crashed daemon process are transitioned to `failed` (`error_summary = "daemon_restarted"`), and stale `scope_leases` whose task is in `InProgress` are released and the task reset to `Pending` (preserving `cli_session_id` on the prior `WorkerRunRecord` for optional resume).

---

## Section 3: Capability Library, 4-Layer Merge, Hot Memory Compiler & `skill_read`

### 3.1 Filesystem Layout & Append-Only Version Snapshots

All three capability kinds (**Prompt**, **Skill**, **Scenario**) share one three-tier directory layout (`project > global > builtin`) with Git-friendly plain text files and append-only content snapshots:

```text
# 1. Built-in Layer (embedded in binary via include_str!)
assets/
  prompts/<prompt_id>.md
  skills/<skill_id>/SKILL.md (+ optional references/*)
  scenarios/<scenario_id>.yaml

# 2. Global User Layer (~/.swarmoo/ or $SWARMOO_HOME)
~/.swarmoo/
  prompts/<prompt_id>.md
  skills/<skill_id>/
    SKILL.md
    references/**
    scripts/**
  scenarios/<scenario_id>.yaml
  .versions/
    prompts/<prompt_id>/
      manifest.json                     # [{version: 1, sha256, created_at, note}, ...]
      v1.md
      v2.md
    skills/<skill_id>/
      manifest.json
      v1/SKILL.md (+ references/**, scripts/**)
      v2/SKILL.md ...
    scenarios/<scenario_id>/
      manifest.json
      v1.yaml
  bundles/
    <bundle_sha256>.json                # Immutable ResolvedCapabilityBundle pinned by in-flight runs

# 3. Project Layer (<primary_repo_path>/.swarmoo/)
<project_repo>/.swarmoo/
  prompts/<prompt_id>.md
  skills/<skill_id>/
    SKILL.md
    references/**
    scripts/**
  scenarios/<scenario_id>.yaml
  ratchets.yaml                         # Project-level trusted Daemon Ratchets
  .versions/                            # Same append-only structure scoped to project layer
```

**Versioning & Rollback Invariants**:
1. Every `save_asset` or `import_skill_dir` computes the canonical SHA-256 of the asset tree. If identical to the latest snapshot in `.versions/<kind>/<id>/manifest.json`, no duplicate version is minted.
2. Otherwise, `version = prev_max + 1` is written atomically (`tmp -> rename`) into `.versions/<kind>/<id>/v<version>` BEFORE updating the live file.
3. **Rollback is strictly append-only**: rolling back `<id>` to `@vK` reads snapshot `vK`, writes it as the live asset, and appends snapshot **`v(N+1)`** with `note = "rollback_from_vK"`. Past `@vM` pins on historical runs never mutate or disappear.
4. Built-in assets implicitly start at `@v1` (`AssetLayer::Builtin`). Deleting a `Global` or `Project` override removes the live override file (falling back to the lower file layer) while keeping `.versions/` intact for recovery.

### 3.2 Built-In Asset Discipline (AGY Swarm + `orca-flow` Synthesis)

Built-in `assets/prompts/*.md` MUST preserve both `3rd/agy-swarm` coordination invariants and `3rd/orca-flow` execution invariants:
- From `3rd/agy-swarm`: `@mention` strictly as a wakeup doorbell (never CC), results-not-status (no greetings or bare `"done"` posts), disjoint file ownership (`write_allowlist`), refer to artifacts by Blackboard key or run ID rather than re-quoting logs, and compact `handoff.md` pointers on pause/rotation.
- From `3rd/orca-flow`: align-before-acting, test-first at module seams, scoped + dependent-caller verification (`check-changed`), pre-review `deslop` pass, structured `BLOCKER` (`file:line` + repro rationale) vs `NIT` separation, mutual exclusion of Specialist (`reviewer.md`) vs Final (`final_reviewer.md`) review, and distilling recurring defects into deterministic **Ratchets**.
- Every built-in **Prompt** `tools` frontmatter array is updated to include `skill_list` and `skill_read` so both writable **Workers** and read-only **Reviewers** can pull `on_demand` **Skills**.

### 3.3 Deterministic 4-Layer Merge Algorithm

`CapabilityLibrary` is a pure synchronous filesystem module (`crates/swarmoo-capabilities` depends ONLY on `swarmoo-core`, with zero `SwarmooStore` dependency). `DaemonCore` reads `bindings: &[CapabilityBinding]` and `trust_map` from `SwarmooStore` and passes them into `CapabilityLibrary::resolve_bundle` (while `CapabilityLibrary::list_assets` performs fast `<50 µs` in-memory case-insensitive substring/token filtering across `id`, `display_name`, `description`, and `stripped_body`).

Given `(project_id, project_primary_repo, bindings, role: BotRole, bot_id: Option<&str>, task: Option<&BlackboardTask>)`, `CapabilityLibrary::resolve_bundle` executes deterministically with zero ambient host leakage:

```text
Inputs ordered from lowest to highest precedence:
  L1: Global binding          (project_id == "", BindingScope::Global)
  L2: Project binding         (project_id == P,  BindingScope::Project(P))
      + Project Scenarios[0..K] in declared order
  L3: Global Role binding     (project_id == "", BindingScope::Role(role))
      -> Project Role binding (project_id == P,  BindingScope::Role(role))
      -> Bot binding          (project_id == P,  BindingScope::Bot(bot_id), if resident Bot)
  L4: Task / Run overrides    (BindingScope::Task(task_id) + task.scenarios[0..M], task.prompt_override & task.skill_ops)
```

1. **Effective Risk Lane (Monotonic Max Severity)**:
   - Start with `lane = task.map(|t| t.lane).unwrap_or(RiskLane::Standard)`.
   - Fold every attached `ScenarioAsset` across L2 and L4: `effective_lane = max(effective_lane, scenario.default_lane)` (`Fast < Standard < Full`). A Scenario can elevate rigor, never silently downgrade an explicit higher lane.
2. **Pre-Run Frozen Trusted Ratchets (Deduplicated Ordered Union)**:
   - Read `<project_primary_repo>/.swarmoo/ratchets.yaml` **strictly from `project.primary_repo_path` before spawning any Worker** (never from a mutable worktree post-run!).
   - Collect `RatchetSpec`s in order from: `<project_primary_repo>/.swarmoo/ratchets.yaml` -> L2 `Scenarios` -> L4 `Scenarios` -> `task.ratchets`.
   - Deduplicate by `ratchet.id` (later layer wins on identical `id`, preserving first-seen execution order) and freeze the resulting `Vec<RatchetSpec>` inside `ResolvedCapabilityBundle`.
3. **Single-Value Prompt Resolution (Last-Writer-Wins)**:
   - Baseline default prompt ID for `WorkerRunRole` / `BotRole`:
     - `Admin -> "admin"`, `Planner -> "planner"`, `Worker / Implementer / RaceCandidate* -> "worker"`, `Reviewer / SpecialistReviewer -> "reviewer"`, `FinalReviewer -> "final_reviewer"`.
   - Apply non-`None` `(prompt_override, prompt_version)` sequentially across `L1 -> L2.binding -> L2.scenarios[0..K] -> L3.role -> L3.bot -> L4.scenarios[0..M] -> L4.task`.
   - Resolve `(prompt_id, version_pin)` across file layers `Project > Global > Builtin`. Parse and validate YAML frontmatter, then **strip** the `--- ... ---` block to produce `prompt_body`.
4. **Set-Based Skill Resolution (`BTreeMap<String, (SkillActivationMode, VersionPin)>`)**:
   - Initialize empty ordered map `active_skills`.
   - Fold every `SkillBindingEntry` in sequence across `L1 -> L2.binding -> L2.scenarios -> L3.role -> L3.bot -> L4.scenarios -> L4.task`:
     - `BindOp::Add { mode, version }`: insert or replace `(mode, version)` for `skill_id` (both adds a new skill and overrides activation mode or `@vN` pin of an inherited skill).
     - `BindOp::Disable`: remove `skill_id` from `active_skills` (`Disable` at L4 cleanly removes a Global or Project `Always` skill for a specific task).
   - Resolve each remaining `(skill_id, mode, version_pin)` across `Project > Global > Builtin`, strip frontmatter from `SKILL.md`, and partition into `always_skills` and `on_demand_skills` sorted deterministically by `skill_id`.
5. **Frontmatter Policy Enforcement (`EnforcedRunPolicy`)**:
   - `read_only = role_forces_readonly || prompt.frontmatter.read_only` (where `Planner`, `Reviewer`, `SpecialistReviewer`, and `FinalReviewer` force `read_only = true` unconditionally — a custom prompt override cannot grant write permissions to a Reviewer seat).
   - `model_slot = explicit_slot.or(prompt.frontmatter.model_slot).unwrap_or(role.default_model_slot())`.
   - `allowed_swarmoo_tools`: starts from `prompt.frontmatter.tools` (or full role default if empty), always includes `["skill_list", "skill_read"]`, and when `read_only == true` strips all mutating Swarmoo tools (`bb_cas_set`, `bot_spawn`, `task_create`, `task_submit_pow`).
6. **Immutable `resolved_bundle_hash` Pinning**:
   - Serialize `ResolvedCapabilityBundle` (excluding `bundle_hash`) to canonical JSON, compute `bundle_hash = hex(sha256(bytes))`, and persist `~/.swarmoo/bundles/<bundle_hash>.json` if absent.
   - Store `bundle_hash` on `WorkerRunRecord` and `BlackboardTask` and export `SWARMOO_BUNDLE_HASH=<bundle_hash>` into the subprocess environment so in-flight runs and `skill_read` calls see an immutable snapshot even if the user edits files mid-run.

### 3.4 External `SKILL.md` Directory Import & Script Trust

`CapabilityLibrary::import_skill_dir(src_dir: &Path, target_layer: AssetLayer, project_repo: Option<&Path>)`:
1. Verifies `src_dir.join("SKILL.md")` exists and parses valid `SkillFrontmatter` (`name`, `description`; if `description` is omitted in third-party skills like `3rd/orca-flow/SKILL.md`, extracts `description` from standard Claude/Agent Skill YAML frontmatter!).
2. Derives canonical `skill_id` slug (`[a-z0-9_-]+`, max 64 chars).
3. Walks `SKILL.md`, `references/**`, and `scripts/**` inside `src_dir`:
   - Rejects any path containing `..`, absolute targets, or symlinks resolving outside `src_dir.canonicalize()`.
   - Rejects individual files `> 1 MiB` or total skill package `> 8 MiB`.
4. Copies validated files atomically into the target layer (`~/.swarmoo/skills/<skill_id>/` or `<project>/.swarmoo/skills/<skill_id>/`) and mints version snapshot `@vN`.
5. If `scripts/` contains one or more files, `import_skill_dir` returns `Some(scripts_tree_sha256)` (sorted `(rel_path, file_sha256)` digest) in `ImportedSkillReport`, and `DaemonCore` upserts `skill_script_trust(skill_id, layer, scripts_tree_sha256, trusted = 0)` via `SwarmooStore`. Any later edit whose `scripts_tree_sha256` differs from the stored digest automatically evaluates as `SkillScriptTrust::Untrusted` until explicitly re-approved by the Human.

### 3.5 Priority-Budgeted Hot Memory Compiler (`crates/swarmoo-memory/src/lib.rs`)

`DEFAULT_HOT_TOKEN_BUDGET` increases from `1_500` to `2_500` tokens (configurable via `Config.hot_token_budget`), using the existing CJK-safe conservative estimator `estimate_tokens(text) = non_ascii + ceil(ascii / 4)`.

To guarantee `on_demand` **Skills** remain discoverable even when `always` **Skills** are verbose, the compiler carves out a **reserved floor** (`ON_DEMAND_RESERVE_TOKENS = 250`, or actual size of the `on_demand` index if smaller) before allocating space to `always` **Skills**:

```text
Priority Order (compiled into <profile_dir>/hot_context.md):
  1. ## Role Prompt
     Stripped `bundle.prompt_body` (zero YAML frontmatter).
     Cap: up to 45% of total budget.
  2. ## Assignment & Project Constraints
     Task envelope (`task_id`, `lane`, `scope`, `write_allowlist`, `spec_key`) + Project hard constraints.
     Cap: up to 20% of total budget.
  3. ## Active Skills (Always)
     Each `always_skills` stripped body under `### Skill: <id>@v<version>`.
     Budget ceiling = `total_budget - used_so_far - reserved_on_demand_tokens - blackboard_min_reserve(100)`.
     If an `always` Skill exceeds remaining space, truncate cleanly and append:
     `\n...[truncated to fit Hot Memory; call skill_read(skill_id="<id>") for full instructions]`
  4. ## Available On-Demand Skills (Progressive Disclosure)
     1 line per `on_demand_skills` entry (description clamped to 120 chars):
     `- <id>@v<version>: <description> -> pull via skill_read(skill_id="<id>")`
  5. ## Active Blackboard Pointers
     Versioned keys `project:<id>/<key>@v<ver>` filling any remaining budget up to `total_budget`.
```

### 3.6 `skill_list` & `skill_read` Progressive Disclosure Protocol

Exposed identically over MCP (`mcp__swarmoo__skill_list`, `mcp__swarmoo__skill_read`) and CLI (`swarmoo skill list`, `swarmoo skill read <skill_id> [--path <subpath>]`):

1. **Bundle Scope**: If `SWARMOO_BUNDLE_HASH` (or `run_id`) is provided, loads `~/.swarmoo/bundles/<hash>.json` so the **Worker** sees the exact pinned skill set (`always` + `on_demand`) and pinned `@vN` snapshot paths. Otherwise resolves live bindings for `(project_id, bot_id)`.
2. **`skill_list` Output**: Returns compact JSON array of `{ skill_id, version, mode, description, references: [...], scripts: [...], script_trust }`.
3. **`skill_read(skill_id, subpath: Option<String>)` Validation & Telemetry**:
   - Defaults `subpath` to `"SKILL.md"`.
   - Validates `subpath`: rejects empty strings, absolute paths, `\`, `..`, or any path outside `SKILL.md`, `references/**`, or `scripts/**`.
   - Resolves against the pinned version snapshot directory (`.versions/skills/<id>/v<version>/` or embedded builtin table) via `CapabilityLibrary::read_skill_file`, enforces `<= 256 KiB` UTF-8 read cap, and returns `{ skill_id, version, path: subpath, content, references, scripts }`.
   - `DaemonCore` atomically records hit telemetry in `SwarmooStore`: `INSERT INTO skill_telemetry (skill_id, hit_count, last_used_at, last_caller_id) VALUES (?1, 1, ?2, ?3) ON CONFLICT(skill_id) DO UPDATE SET hit_count = hit_count + 1, last_used_at = excluded.last_used_at, last_caller_id = excluded.last_caller_id;`.

---

## Section 4: Deterministic Scheduler State Machine

### 4.1 Task Lifecycle State Machine

```mermaid
stateDiagram-v2
    [*] --> Blocked: TaskUpsert (unmet deps or missing Lane C spec)
    [*] --> Pending: TaskUpsert (deps Done & valid)
    Blocked --> Pending: Upstream dep Done / Human confirms single-engine Race
    Pending --> InProgress: ScopeLease acquired + Worker(s) spawned
    InProgress --> Ratcheting: Headless WorkerRun finished OR Track-1 Bot TaskSubmitPow
    InProgress --> Escalated: WorkerRun Failed/Cancelled/TimedOut (unrecoverable)
    Ratcheting --> Done: Lane A (Fast) & all Ratchets + allowlist pass
    Ratcheting --> InProgress: Single run (Lane A/B/C) 1x auto-repair (ratchet_attempts < 2, resume sid)
    Ratcheting --> Escalated: Ratchet failed after repair (ratchet_attempts >= 2) OR untrusted script
    Ratcheting --> ReadyForReview: Lane B (Standard) OR Lane C (Full Single) Ratchets pass
    Ratcheting --> RaceJudging: Lane C (Full Race) >=1 candidate passed Ratchets
    ReadyForReview --> Reviewing: Heterogeneous Reviewer spawned (read-only)
    Reviewing --> Reviewing: Reviewer exited without task_review (1x auto-resume, attempt 1 -> 2)
    Reviewing --> Done: Approved (0 active BLOCKERs; NITs recorded)
    Reviewing --> Rework: >=1 Accepted BLOCKER & review_rounds < 2
    Reviewing --> Escalated: >=1 Accepted BLOCKER & review_rounds >= 2 OR Reviewer omitted verdict twice
    Rework --> InProgress: Session-resumed Implementer Worker spawned
    RaceJudging --> RaceJudging: FinalReviewer exited without task_review (1x auto-resume, attempt 1 -> 2)
    RaceJudging --> Done: Winner selected & merged; loser Worktree torn down
    RaceJudging --> Escalated: Both candidates rejected OR FinalReviewer omitted verdict twice
    Escalated --> Pending: Human resolves User Inbox item (retry/unblock)
    Escalated --> Done: Human Drops all remaining BLOCKERs via adjudication
```

### 4.2 True Task DAG & Cycle Rejection

1. **Upsert Cycle Gate (`400 invalid_dag_cycle`)**:
   - On `TaskUpsert`, load existing `(task_id -> deps)` edges for `project_id`, overlay the candidate `(id, deps)`, reject self-dependencies (`id in deps`) and unknown `dep_id`s (`400 unknown_dependency`), and run DFS 3-color cycle detection.
   - If a back-edge is detected, reject the write before touching SQLite with `IpcResponse::Error { code: "invalid_dag_cycle", message: "cycle detected: T-1 -> T-2 -> T-1" }` (mapped to HTTP `400` in `debug_api.rs`).
2. **Automatic `Blocked` / `Pending` Status**:
   - If any `dep_id` in `deps` has `status != TaskStatus::Done`, `Scheduler` forces `task.status = TaskStatus::Blocked` regardless of caller-supplied `Pending`.
   - For `RiskLane::Full`, `Scheduler` verifies `spec_key` references an existing entry in `blackboard_entries` under `project:<project_id>`. If `spec_key` is `None` on `TaskUpsert`, reject immediately with `400 spec_required_for_full_lane`.
3. **Zero-Latency Downstream Cascade**:
   - Whenever `task_X` transitions to `TaskStatus::Done`, `Scheduler` queries all `Blocked` tasks in `project_id` whose `deps` contain `task_X.id`, promotes every task whose `deps` are now all `Done` to `TaskStatus::Pending` inside the same SQLite transaction, releases `task_X`'s `ScopeLease`, and calls `scheduler_notify.notify_one()`.

### 4.3 Deterministic Scope & Path Lease (`ScopeLeaseTable`)

`crates/swarmoo-daemon/src/lease.rs` serializes conflicting writes across both Git **Worktree** projects and non-Git directory projects:

1. **Path Pattern Normalization**:
   - Every `write_allowlist` entry is normalized to forward-slash repo-relative form (`./a/b` -> `a/b`, trailing `/` stripped). Any `..` or leading `/` is rejected on `TaskUpsert` (`400 invalid_write_allowlist`).
   - Extract each pattern's **static literal prefix** up to the first glob metacharacter (`*`, `?`, `[`, `{`): e.g. `"crates/swarmoo-core/src/*.rs"` -> prefix `"crates/swarmoo-core/src"`, `"crates/**"` -> prefix `"crates"`, `"*"` -> prefix `""` (root wildcard).
2. **Conflict Predicate (`conflicts(a: &LeaseRequest, b: &ScopeLeaseRecord) -> bool`)**:
   - Different `project_id` -> `false`.
   - `a.scope == b.scope` (case-sensitive normalized slug; default `"repo-root"` when unspecified and `write_allowlist` is empty) -> `true`.
   - Either `a.write_allowlist.is_empty()` or `b.write_allowlist.is_empty()` -> `true` (an unconstrained task conflicts with all tasks in the same project).
   - For any pair `(pa, pb)` of static prefixes from `a` and `b`: if `pa.is_empty() || pb.is_empty() || pa == pb || pa.starts_with(&format!("{pb}/")) || pb.starts_with(&format!("{pa}/"))`, or `Glob(a_pat)` matches `pb` / `Glob(b_pat)` matches `pa` -> `true`.
   - Otherwise -> `false` (disjoint scopes and disjoint path subtrees dispatch concurrently!).
3. **Lease Lifetime**:
   - Acquired atomically when a `Pending` task transitions to `InProgress`.
   - **Held continuously** across `InProgress -> Ratcheting -> ReadyForReview -> Reviewing -> Rework` so no second task can mutate overlapping paths while a task is being ratcheted, reviewed, or reworked.
   - Released atomically when the task reaches `Done`, `Escalated` (optional configurable release-on-escalation: default **released on `Escalated`** after snapshotting branch/worktree so one escalated task does not deadlock unrelated pending tasks in the same scope, and re-acquired on retry), or is deleted/cancelled.
4. **Git vs Non-Git Execution Directory & `.swarmoo/**` Write Protection**:
   - **Git Project** (`is_git_repository(&project.primary_repo_path) && has_git_head_commit(&project.primary_repo_path)`): allocates an isolated **Worktree** (`~/.swarmoo/worktrees/<project_id>/<task_id>`) on branch `swarmoo/<task_id>`, runs `bootstrap_workspace`, and checks `check_write_allowlist` against `HEAD` / base ref during `Ratcheting`. (A `git init` repository with 0 commits automatically falls back to non-Git directory mode below rather than failing `git worktree add`.)
   - **Non-Git Directory Project**: `ScopeLease` guarantees disjoint path ownership directly inside `project.primary_repo_path`; before spawning the **Worker**, `RatchetExecutor` snapshots `(rel_path -> mtime_ns, size, sha256)` of the project tree (excluding `.swarmoo/bundles/`, `target/`, `node_modules/`, `.git/`) so post-run `write_allowlist` verification works deterministically without Git.
   - **Unconditional `.swarmoo/**` Protection**: Both Git and non-Git `check_write_allowlist` checks unconditionally forbid Worker creation or modification of any file under `.swarmoo/**` (even when `write_allowlist` is empty or `["**"]`), preventing a Worker from tampering with project prompts, skills, scenarios, or `ratchets.yaml`.

### 4.4 Risk Lanes A / B / C, `TaskSubmitPow` & `Race` Execution Rules

| Property | Lane A (`Fast`) | Lane B (`Standard`) | Lane C (`Full`) |
| --- | --- | --- | --- |
| Pre-dispatch spec gate | None | None | Mandatory `spec_key` existing on Project **Blackboard** |
| Implementer execution | 1 `Implementer` **Worker** | 1 `Implementer` **Worker** | `Single`: 1 `Implementer`; `Race`: 2 parallel **Workers** (`RaceCandidateA`, `RaceCandidateB`) in 2 isolated Git **Worktrees** |
| Daemon **Ratchets** + `write_allowlist` | Mandatory (`ratchet_attempts <= 2`: 1x session-resumed repair) | Mandatory (`ratchet_attempts <= 2`: 1x session-resumed repair before Reviewer spawns!) | Mandatory (`Single`: 1x session-resumed repair; `Race`: runs per candidate before `FinalReviewer` spawns) |
| Independent Review | **0** (skip directly to `Done`) | **1** heterogeneous read-only `SpecialistReviewer` (`reviewer.md`) | **1** heterogeneous read-only `FinalReviewer` (`final_reviewer.md`) — mutually exclusive with Specialist review |
| Automatic Rework Cap | 0 review rounds (1x ratchet repair) | Max **1** automatic review rework (`review_rounds` hard cap = **2** total review passes) | `Single`: max **1** automatic review rework (`review_rounds <= 2`); `Race`: single final judgment (winner merged or escalated) |
| Escalation sink | User **Inbox** (`Blocker`) | User **Inbox** (`Blocker`) | User **Inbox** (`Blocker` / `Decision`) |

**`TaskSubmitPow` Semantics (Never Bypasses `Ratcheting`)**:
- **Track-2 Headless Tasks (`assignee_bot_id.is_none()`)**: Calling `task_submit_pow` merges Worker-reported `pow.commands`, `diff_stat`, and `notes` into `BlackboardTask.pow_evidence_json` as supplemental metadata **without** changing `TaskStatus`. Only `WorkerRun` process completion transitions `InProgress -> Ratcheting`.
- **Track-1 Resident PTY Bot Tasks (`assignee_bot_id.is_some()`)**: Calling `task_submit_pow` persists `pow` and transitions `InProgress -> Ratcheting` (never jumping straight to `ReadyForReview` or `Done`), so Daemon **Ratchets** and `check_write_allowlist` always run first.

**Reviewer Exit Without Calling `task_review` (Anti-Wedge Guarantee)**:
- If a `SpecialistReviewer` or `FinalReviewer` subprocess exits (`0` or non-zero) while the task is still in `Reviewing` or `RaceJudging` (i.e. `task_review` was not called during the turn):
  - If `run.attempt == 1` and `run.cli_session_id.is_some()`, `Scheduler` auto-resumes the Reviewer **once** (`attempt = 2`) with a strict prompt demanding an immediate `task_review` call.
  - Otherwise (`attempt >= 2` or no session/rate-limit failure), `Scheduler` transitions the task to `TaskStatus::Escalated`, releases its `ScopeLease`, and posts a `User` **Inbox** `InboxCategory::Blocker` (`reviewer_missing_verdict`) attaching the Reviewer's stdout transcript.

**Lane C `Race` Winner Selection & Cleanup Protocol**:
1. Requires a Git repository with at least one commit (`!(is_git_repository && has_git_head_commit)` -> `400 race_requires_git_repo_with_head`).
2. Allocates two isolated Git **Worktrees** from the same base commit:
   - `wt-a`: `~/.swarmoo/worktrees/<project_id>/<task_id>-race-a` (`branch = swarmoo/<task_id>-race-a`, engine `E_a`)
   - `wt-b`: `~/.swarmoo/worktrees/<project_id>/<task_id>-race-b` (`branch = swarmoo/<task_id>-race-b`, engine `E_b`, `E_b != E_a`)
3. Spawns `RaceCandidateA` and `RaceCandidateB` concurrently under one shared `ScopeLease`.
4. Runs frozen Daemon **Ratchets** and `check_write_allowlist` independently in `wt-a` and `wt-b`:
   - **0 candidates pass Ratchets**: transition directly to `Escalated` (releasing `ScopeLease` and posting User **Inbox** `Blocker` with both Ratchet failure logs).
   - **1 candidate passes Ratchets**: failing candidate is immediately disqualified; passing candidate undergoes `FinalReviewer` high-bar audit against `spec_key`.
   - **Both candidates pass Ratchets**: transition to `RaceJudging`; spawn one read-only `FinalReviewer` (`cwd = wt-a`, `extra_read_dirs = [wt-b]`, plus pre-rendered diff stats & Ratchet summaries for both candidates in the prompt so `ClaudeCode`, `Codex`, and `Agy` all have full read-only filesystem access to both `wt-a` and `wt-b`).
5. `FinalReviewer` submits `task_review` with `winner_candidate: Some("a" | "b")` and `0` active `Blocker`s:
   - Winner branch is fast-forwarded / checked out as `swarmoo/<task_id>` (`winner_run_id` recorded on `BlackboardTask`).
   - Loser **Worktree** and temporary `*-race-*` branch are deterministically cleaned up via `WorktreeManager::teardown(&project.primary_repo_path, &loser_wt_path, true)` followed by `run_git(Some(&project.primary_repo_path), &["branch", "-D", &loser_branch])`, while the loser's `WorkerRunRecord`, token ledger entry, and diff stat remain persisted in SQLite.

### 4.5 Structured Review Validation & `Accept / Drop` Adjudication

1. **Strict `BLOCKER` vs `NIT` Contract**:
   - Every `ReviewFinding` with `severity == ReviewSeverity::Blocker` MUST contain:
     - `file`: non-empty relative path string,
     - `line`: `Some(n)` where `n >= 1`,
     - `rationale`: non-empty concrete fault or reproduction explanation.
   - Missing any of the three returns `IpcResponse::Error { code: "invalid_blocker_finding", message: "BLOCKER requires file, line >= 1, and fault/repro rationale" }` (`400`), forcing the Reviewer to provide actionable evidence.
   - `ReviewSeverity::Nit` findings default `adjudication = None`, are stored in `BlackboardTask.review_reports`, and **never** prevent `approved = true` or trigger `Rework`.
   - `approved` is derived deterministically by the `Scheduler` (ignoring inconsistent boolean flags): `effective_approved = findings.iter().filter(|f| f.severity == Blocker && f.adjudication != Some(Drop)).count() == 0 && (!is_race || winner_candidate.is_some())`.
2. **Adjudication (`Accept` / `Drop`)**:
   - By default, every valid `Blocker` starts as `Some(FindingAdjudication::Accept)`.
   - While `review_rounds < 2`, accepted `Blocker`s automatically transition the task to `Rework` and immediately resume the Implementer's `cli_session_id` with the batched `Blocker` list.
   - On round `2`, if `>= 1` accepted `Blocker` remains, the task transitions to `Escalated` and posts a `User` **Inbox** item (`InboxCategory::Blocker`).
   - At any point in `Rework` or `Escalated`, the Human may call `TaskAdjudicateFinding { task_id, report_round, finding_index, adjudication: Accept | Drop, note }`. If `Drop`ping a false-positive reduces active `Blocker` count to `0`, `Scheduler` immediately promotes the task to `Done`, releases its `ScopeLease`, and notifies downstream DAG dependents.

### 4.6 Trusted Daemon Ratchet Executor (`crates/swarmoo-daemon/src/ratchet.rs`)

1. **Frozen Pre-Run Authority Rule**: **Ratchets** are resolved **before** Worker launch from `<project.primary_repo_path>/.swarmoo/ratchets.yaml`, project/task-bound `ScenarioAsset.ratchets`, and Human/Admin-created `TaskSpec.ratchets`, and frozen into `ResolvedCapabilityBundle` (`~/.swarmoo/bundles/<bundle_hash>.json`). `RatchetExecutor` runs ONLY the frozen `bundle.ratchets` (never re-reading `.swarmoo/ratchets.yaml` from a Worker's worktree), and an unprivileged **Worker** calling MCP `task_create` cannot attach custom shell `ratchets` (`403 untrusted_ratchet_origin`).
2. **Untrusted Skill Script Gate (Absolute & Relative Path + Shell Token Scan)**:
   - Before executing any `RatchetSpec`, `RatchetExecutor` checks **first** that no files under `.swarmoo/**` were modified in the working tree (`ratchet_id = "__protected_swarmoo_dir__"`).
   - It then inspects `command` and every `arg` (both by resolving candidate paths relative to `exec_cwd` / `primary_repo_path` and by scanning shell command strings for substrings matching `.swarmoo/skills/<id>/scripts` or `<swarmoo_home>/skills/<id>/scripts`).
   - If any referenced skill `<id>` has `trusted == false` in `skill_script_trust(id, layer)` or its live `scripts_tree_sha256` mismatches the approved digest, execution aborts immediately, the task moves to `Escalated` (releasing `ScopeLease`), and a `User` **Inbox** `InboxCategory::Approval` item (`untrusted_skill_script`) is created.
3. **Isolated Execution**:
   - Runs sequentially inside the task's **Worktree** (or `working_subdir`), in its own process group (`setpgid` / Job Object), with `timeout_secs` enforced via `tokio::time::timeout`.
   - Captures exit code, wall-clock `duration_ms`, and last `4 KiB` UTF-8 summary of combined stdout/stderr, appending `RatchetResult { verified_by_daemon: true, .. }` to `PowEvidence.ratchets`.
   - Verified `check_write_allowlist` (including unconditional `.swarmoo/**` write rejection) runs both before and after Ratchets; any out-of-allowlist modification fails with `ratchet_id = "__write_allowlist__"`.

### 4.7 Dynamic Heterogeneous Engine Router

`EngineRouter::select_for_task(installed: &BTreeSet<EngineKind>, quota: &QuotaSnapshot, tiering: &ModelTieringConfig, req: EngineRouteReq)`:

1. Filter `candidates = installed.iter().copied().filter(|e| e.supports_headless() && !quota.blocked_engines.contains(e)).collect::<Vec<_>>()`.
   - If `candidates.is_empty()` (e.g. all installed engines are currently rate-limited), task stays `Pending` until the `3s` maintenance tick sees a quota reset window clear (or Human unblocks).
2. **Implementer Selection**: Picks preferred engine for `ModelSlot::Coder` from `tiering.coder` if in `candidates`, else highest-remaining-quota engine in `candidates` (deterministic tie-break: `ClaudeCode > Codex > Agy`).
3. **Reviewer Selection (Lane B & Lane C Single)**:
   - Filter `diverse = candidates.iter().copied().filter(|&e| e != implementer_engine).collect::<Vec<_>>()`.
   - If `!diverse.is_empty()`: select preferred `ModelSlot::Reviewer` engine from `diverse` -> **true heterogeneous review**.
   - If `diverse.is_empty()` (**single-engine host**):
     - **Lane B (`Standard`)** & **Lane C (`Full` `Single`)**: allow same-engine fallback in a fresh read-only headless session (`--resume` is NEVER shared between Implementer and Reviewer!), attach `fallback_warning = Some("single_engine_host: reviewer fell back to <engine>")` on `WorkerRunRecord`, and emit `IpcEvent::SchedulerNotice`.
4. **Race Selection (Lane C `Race`)**:
   - If `candidates.len() >= 2`: pick top two distinct engines `(E_a, E_b)` (respecting `task.race_engines` hints when available); for `FinalReviewer`, pick `E_c` (`!= E_a && != E_b`) when `candidates.len() >= 3`, else pick from `candidates` in a fresh read-only session.
   - If `candidates.len() == 1` (**single-engine host**): **do NOT silently run two identical-engine Race worktrees**. Pause task in `Blocked`, emit `User` **Inbox** `InboxCategory::Decision` (`payload.kind = "single_engine_race_confirm"`, options: `approve = degrade to Full Single on <engine>`, `reject = keep Blocked / cancel`). Resolving the Inbox item with `approved = true` flips `execution_mode = Single` and fires `scheduler_notify.notify_one()`.

### 4.8 Event-Driven Server Loop (`crates/swarmoo-daemon/src/server.rs`)

```rust
let mut maintenance = tokio::time::interval(Duration::from_secs(3));
maintenance.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

loop {
    tokio::select! {
        _ = shutdown_rx.changed() => {
            if *shutdown_rx.borrow() { break; }
        }
        _ = core.scheduler_notify().notified() => {
            core.dispatch_scheduler(Utc::now().timestamp()).await;
        }
        _ = maintenance.tick() => {
            core.maintenance_tick(Utc::now().timestamp()).await;
        }
        accepted = listener.accept() => {
            if let Ok(stream) = accepted {
                let core_conn = Arc::clone(&core);
                tokio::spawn(async move { handle_connection(core_conn, stream).await; });
            }
        }
    }
}
```

Every `TaskUpsert`, `TaskSubmitPow`, `TaskReviewSubmit`, `TaskAdjudicateFinding`, `WorkerRun` completion, `InboxResolve`, and `QuotaProbeNow` calls `self.scheduler_notify.notify_one()`, achieving sub-millisecond dispatch latency with zero idle SQLite polling.

---

## Section 5: Dual-Track Runtime Contract

### 5.1 Track 1 vs Track 2 Separation of Responsibilities

| Dimension | Track 1: Resident PTY **Bots** (`BotHub`) | Track 2: Headless **Workers** (`WorkerSupervisor`) |
| --- | --- | --- |
| Primary purpose | Long-lived human-collaborative TTY sessions (optional `Admin`, `Planner`, pair-coder) | Ephemeral task-scoped `Implementer`, `SpecialistReviewer`, `FinalReviewer`, `RaceCandidate` runs |
| OS Subprocess transport | Interactive PTY (`swarmoo-pty`) + `swarmoo-vt::Terminal` (`80x24`+) | Headless `tokio::process::Command` (`stdin = null`, piped line-buffered `stdout` + `stderr`) |
| Prompt/State detection | `StateDetector` + `PromptTracker` + OSC hooks + Ctrl+C (`\x03`) | **None** — structured NDJSON / `stream-json` events + exit code |
| Session continuity | Long-lived interactive REPL + context-budget `Hot Handoff` rotation | Capture native `cli_session_id` on run 1; pass `--resume` / `resume` / `--conversation` on rework |
| Cancellation | Ctrl+C (`\x03`) or PTY teardown | Process-group kill (`killpg(SIGTERM -> 1.5s -> SIGKILL)` / Windows Job Object close) |
| Live observation | Read/write `PtyAttach` + `PtyInput` in GUI, TUI, Debug API, Remote Web | Read-only ANSI log projection into `swarmoo_vt::Terminal` (`WorkerOutput` events) |

### 5.2 Verified Headless CLI Invocation Templates (`crates/swarmoo-cli-adapter/src/headless.rs`)

All headless **Workers** inherit `Bare Profile` isolation by default (`SWARMOO_HOME`, `SWARMOO_PROJECT_ID`, `SWARMOO_TASK_ID`, `SWARMOO_RUN_ID`, `SWARMOO_BOT_ID=<run_id>`, `SWARMOO_BUNDLE_HASH`, `PATH` prepended with `<shim_dir>:<swarmoo_exe_dir>`), and write the compiled **Hot Memory** to `<profile_dir>/hot_context.md`.

#### 1. Claude Code (`claude 2.1.352+`)
```text
Program: claude
Cwd:     <worktree_or_project_path>
Args:
  -p
  --output-format stream-json
  --verbose
  --permission-prompts none                              # Mandatory with stdin=null so headless runs never hang on SDK host prompts
  --append-system-prompt-file <profile_dir>/hot_context.md
  --settings <profile_dir>/claude_settings.json          # {"disableAllHooks": true}
  --disable-slash-commands
  --strict-mcp-config
  --mcp-config <profile_dir>/mcp.json                    # mounts `swarmoo mcp` with SWARMOO_RUN_ID & SWARMOO_BUNDLE_HASH
  --no-chrome
  [--add-dir <extra_read_dir>...]                        # Set on RaceJudging FinalReviewer to grant read access to sibling wt-b
  [--resume <cli_session_id>]                            # Present on Rework / Ratchet repair / missing-verdict retry rounds
  [--model <model>] [--effort <effort>]
  # Read-only Reviewer (SpecialistReviewer / FinalReviewer):
  --allowedTools "Read,Glob,Grep,mcp__swarmoo__skill_list,mcp__swarmoo__skill_read,mcp__swarmoo__project_list,mcp__swarmoo__bb_get,mcp__swarmoo__bb_search,mcp__swarmoo__inbox_send,mcp__swarmoo__inbox_list,mcp__swarmoo__inbox_ack,mcp__swarmoo__chat_post,mcp__swarmoo__chat_list,mcp__swarmoo__bot_list,mcp__swarmoo__task_list,mcp__swarmoo__task_review"
  --disallowedTools "Edit,Write,NotebookEdit,Bash,Task,Skill,mcp__swarmoo__bb_cas_set,mcp__swarmoo__bot_spawn,mcp__swarmoo__task_create,mcp__swarmoo__task_submit_pow"
  # Writable Implementer / RaceCandidate (SafetyMode::Tiered — isolated by Worktree/ScopeLease + PATH shims + check_write_allowlist):
  --permission-mode auto
  --allowedTools "Read,Edit,Write,Glob,Grep,Bash,mcp__swarmoo__*"
  --disallowedTools "Task,Skill"
  # Writable Implementer / RaceCandidate (SafetyMode::Yolo):
  --dangerously-skip-permissions
  --allowedTools "mcp__swarmoo__*,Bash(swarmoo *)"
  --disallowedTools "Task,Skill"
  <assignment_or_rework_delta_prompt>
Env:
  CLAUDE_CODE_DISABLE_AUTO_MEMORY=1
  CLAUDE_CODE_DISABLE_FILE_MENTIONS=1
```

#### 2. OpenAI Codex CLI (`codex 0.180.0+`)
Note: `codex exec` requires all execution flags (`--no-subagents`, `--no-read-memories`, `--ignore-rules`, `-C`, `-s`, `--add-dir`, `-m`, `--effort`) to appear **strictly before** the `resume` subcommand token (`codex exec <flags> resume <sid> <prompt>`).

```text
Program: codex
Cwd:     <worktree_or_project_path>
Args (Initial Run):
  exec
  --json
  --skip-git-repo-check
  --no-subagents
  --no-read-memories
  --ignore-rules
  -C <worktree_or_project_path>
  [--add-dir <extra_read_dir>...]                        # Set on RaceJudging FinalReviewer so -s read-only can read sibling wt-b
  -s <read-only | workspace-write>
  [--dangerously-bypass-approvals-and-sandbox]           # Only when !read_only && SafetyMode == Yolo
  -c project_doc_max_bytes=0
  -c developer_instructions="<toml_escaped_hot_context>"
  -c mcp_servers.swarmoo.command="<swarmoo_exe>"
  -c mcp_servers.swarmoo.args=["mcp"]
  -c mcp_servers.swarmoo.env={SWARMOO_HOME="...",SWARMOO_BOT_ID="<run_id>",SWARMOO_RUN_ID="<run_id>",SWARMOO_PROJECT_ID="...",SWARMOO_TASK_ID="...",SWARMOO_BUNDLE_HASH="..."}
  -c mcp_servers.swarmoo.default_tools_approval_mode="approve"
  [-m <model>]
  [--effort <effort>]
  <assignment_prompt>

Args (Rework / Resume Run — all flags strictly precede `resume`):
  exec
  --json
  --skip-git-repo-check
  --no-subagents
  --no-read-memories
  --ignore-rules
  -C <worktree_or_project_path>
  [--add-dir <extra_read_dir>...]
  -s <read-only | workspace-write>
  [--dangerously-bypass-approvals-and-sandbox]
  -c project_doc_max_bytes=0
  -c mcp_servers.swarmoo.command="<swarmoo_exe>"
  -c mcp_servers.swarmoo.args=["mcp"]
  -c mcp_servers.swarmoo.env={...}
  -c mcp_servers.swarmoo.default_tools_approval_mode="approve"
  [-m <model>]
  [--effort <effort>]
  resume <cli_session_id> <rework_delta_prompt>
```

#### 3. Antigravity CLI (`agy 1.6.4+`)
Because `agy --settings` accepts `trustedWorkspaces` and `permissions.allow` (`command(...)` prefix rules) and rejects `mcpServers`, headless `agy` **Workers** invoke the `swarmoo` CLI directly on `PATH`:
- **Writable `agy_settings.json`**: `trustedWorkspaces: [<cwd>, <profile_dir>]`, `permissions.allow: ["command(swarmoo)", "command(<swarmoo_exe>)"]`. Both `Tiered` and `Yolo` headless writable runs use `--mode auto` (never `--mode accept-edits`, which auto-denies shell build/test commands in headless `-p` mode), relying on Worktree/`ScopeLease` isolation, Swarmoo `PATH` shims (`rm`/`git`), and post-run `check_write_allowlist`.
- **Read-Only Reviewer `agy_settings.json`**: `trustedWorkspaces: [<cwd>, <profile_dir>, <optional_wt_b>]`, and **scoped read-only** `permissions.allow` preventing any mutating `swarmoo` subcommand:
  `["command(swarmoo skill list)", "command(swarmoo skill read)", "command(swarmoo project list)", "command(swarmoo bb get)", "command(swarmoo bb search)", "command(swarmoo inbox)", "command(swarmoo chat)", "command(swarmoo msg)", "command(swarmoo bot list)", "command(swarmoo task list)", "command(swarmoo task review)", "command(swarmoo status)"]`.
  Uses `--mode plan` **without** `--sandbox` (`--mode plan` blocks file edits while keeping `AF_UNIX connect()` to `~/.swarmoo/daemon.sock` reachable outside Seatbelt `(deny default)`).

```text
Program: agy
Cwd:     <worktree_or_project_path>
Args:
  -p
  --output-format stream-json
  --disable-slash-commands
  --settings <profile_dir>/agy_settings.json
  --add-dir <profile_dir>
  [--add-dir <extra_read_dir>...]                        # Set on RaceJudging FinalReviewer for sibling wt-b
  [--conversation <cli_session_id>]                      # Present on Rework / Ratchet repair / missing-verdict retry rounds
  # Read-only Reviewer (no --sandbox so daemon.sock IPC stays reachable):
  --mode plan
  # Writable Implementer (Tiered):
  --mode auto
  # Writable Implementer (Yolo):
  --dangerously-skip-permissions --mode auto
  [--model <model>] [--effort <effort>]
  <compiled_prompt_referencing_hot_context_and_task>
```

#### 4. Tier-2 Engines (`OpenCode`, `Pi`, `DshTui`)
`CliCapabilities` gains `pub supports_headless: bool` (`true` for `ClaudeCode`, `Codex`, `Agy`; `false` for `OpenCode`, `Pi`, `DshTui`). Tier-2 CLIs remain fully supported as Track-1 interactive PTY **Bots**, while `EngineRouter` automatically excludes `supports_headless == false` engines from Track-2 headless **Worker** seats.

### 5.3 Normalized Stream-JSON Parser (`StreamEventParser`)

`crates/swarmoo-cli-adapter/src/headless.rs` exposes a pure, allocation-light parser `parse_stream_json_line(engine: EngineKind, line: &str) -> Vec<WorkerStreamEvent>`:

```rust
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum WorkerStreamEvent {
    SessionStarted { cli_session_id: String },
    AssistantDelta { text: String },
    ToolCall { tool: String, summary: String },
    ToolResult { tool: String, is_error: bool, summary: String },
    TokenUsage { input_tokens: u64, output_tokens: u64 },
    RateLimited { resets_at_epoch_secs: Option<i64>, detail: String },
    TurnCompleted { is_error: bool, summary: String },
    UnparsedLine { line: String },
}
```

**Dialect Extraction Rules**:
- **`ClaudeCode` (`stream-json`)**:
  - `{"type":"system","subtype":"init","session_id":"..."}` -> `SessionStarted`
  - `{"type":"assistant","message":{"content":[...]}}` -> `text` blocks emit `AssistantDelta`; `tool_use` blocks emit `ToolCall` (`name`, compact `input` key summary)
  - `{"type":"user","message":{"content":[{"type":"tool_result",...}]}}` -> `ToolResult`
  - `{"type":"result","subtype":"success"|"error_*","is_error":bool,"session_id":"...","usage":{"input_tokens":N,"output_tokens":M},"result":"..."}` -> `SessionStarted` (if not yet captured), `TokenUsage`, and `TurnCompleted` (checking `RateLimitMatcher` on error text to emit `RateLimited` when quota-exhausted).
- **`Codex` (`exec --json`)**:
  - `{"type":"thread.started","thread_id":"..."}` (or `session_id`) -> `SessionStarted`
  - `{"type":"item.completed","item":{"type":"agent_message","text":"..."}}` -> `AssistantDelta`
  - `{"type":"item.started"|"item.completed","item":{"type":"command_execution"|"mcp_tool_call",...}}` -> `ToolCall` / `ToolResult`
  - `{"type":"turn.completed","usage":{"input_tokens":N,"output_tokens":M}}` -> `TokenUsage` + `TurnCompleted { is_error: false }`
  - `{"type":"turn.failed"|"error","error":{"message":"..."}}` -> `RateLimited` (if matching quota patterns) + `TurnCompleted { is_error: true }`.
- **`Agy` (`stream-json`)**:
  - Captures `conversation_id` or `session_id` from `system`/`init`/`result` envelopes -> `SessionStarted`; maps `assistant` text/tool blocks, `tool_result` blocks, and `usage`/`result` envelopes through the same normalizer, falling back gracefully to `UnparsedLine` for non-JSON banner lines so stdout is never lost.

### 5.4 Rework Session Resume & Read-Only Client Terminal Projection

1. **Rework Resume**:
   - When a task enters `Rework` (or Lane A 1x Ratchet repair), `Scheduler` looks up the most recent `Implementer` `WorkerRunRecord` for `task_id`.
   - If `prev.cli_session_id` is `Some(sid)`, `Scheduler` spawns `attempt = prev.attempt + 1` with `resume_session_id = Some(sid)` and a compact delta prompt containing only the accepted `Blocker` findings (`file:line` + `rationale`) or failed `RatchetResult` output.
   - **Cold-Resume Safety Net**: If the resumed CLI exits non-zero within `5s` without emitting any `ToolCall` or `AssistantDelta` (e.g. expired upstream session), `WorkerSupervisor` retries **once** without `resume_session_id`, prepending the prior run's diff stat and summary so work is never stranded.
2. **Client Terminal Projection (`WorkerLogProjector`)**:
   - Formats `WorkerStreamEvent` into readable ANSI lines (`\r\n`-terminated):
     - `SessionStarted` -> `\x1b[1;36m▶ session\x1b[0m <engine> (<cli_session_id>)`
     - `ToolCall` -> `\x1b[1;34m⚙ <tool>\x1b[0m <summary>`
     - `ToolResult { is_error: true }` -> `\x1b[1;31m✗ <tool>\x1b[0m <summary>`
     - `AssistantDelta` -> clean text stream
     - `TurnCompleted` -> `\x1b[1;32m✔ completed\x1b[0m (in=<in> out=<out>)` (or red on error)
   - Feeds bytes into an in-memory `swarmoo_vt::Terminal` (`80x24`, `4,000` scrollback lines) owned by `WorkerSupervisor` (retaining the 32 most recent completed runs in an LRU ring + persisting raw `.jsonl` & `.log` under `~/.swarmoo/logs/workers/<run_id>.jsonl`) and broadcasts `IpcEvent::WorkerOutput { run_id, task_id, seq, data }`.
   - Any GUI canvas, `swarmoo tui`, `GET /api/v1/workers/:run_id/terminal`, or **Remote Access** viewer renders headless **Workers** using the exact same `BotTerminalView` / `TerminalCanvasState` infrastructure as PTY **Bots**, with keyboard input disabled (`read_only = true`).

---

## Section 6: Unified IPC / MCP / CLI / Local Web Debug API / GUI Specification

Per `AGENTS.md` Rule #1, every GUI capability and scheduler action below is synchronously exposed across `IpcRequest`, `crates/swarmoo-daemon/src/debug_api.rs` (`127.0.0.1:7788`), `docs/api.md` (`GET /api.md`), and `crates/swarmoo-daemon/tests/debug_api_contract.rs`.

### 6.1 Unified `IpcRequest` / `IpcResponse` / `IpcEvent` Changes (`crates/swarmoo-core/src/ipc.rs`)

- **Deleted**: `PromptList`, `PromptSave`, `PromptReset`, `PromptExportZip`, `PromptImportZip`, `PromptRollback` (replaced by unified `Capability*` requests), plus `CollabOp` and `PostFilter` in `ops.rs`.
- **Added / Updated `IpcRequest` Variants**:
  - Direct filtered queries (eliminating `PostFilter`):
    - `ProjectList`
    - `BotList { project_id: Option<String> }`
    - `TaskList { project_id: Option<String>, status: Option<TaskStatus>, lane: Option<RiskLane>, task_id: Option<String>, limit: Option<usize> }`
    - `InboxList { scope: String, project_id: Option<String>, bot_id: Option<String>, status: Option<InboxStatus>, limit: Option<usize> }`
  - Unified Capability Library:
    - `CapabilityList { kind: Option<CapabilityKind>, project_id: Option<String>, query: Option<String> }`
    - `CapabilityGet { kind: CapabilityKind, id: String, project_id: Option<String>, version: VersionPin }`
    - `CapabilitySave { kind: CapabilityKind, id: String, layer: AssetLayer, project_id: Option<String>, content: String, note: Option<String> }`
    - `CapabilityDeleteOverride { kind: CapabilityKind, id: String, layer: AssetLayer, project_id: Option<String> }`
    - `CapabilityVersions { kind: CapabilityKind, id: String, layer: AssetLayer, project_id: Option<String> }`
    - `CapabilityRollback { kind: CapabilityKind, id: String, layer: AssetLayer, project_id: Option<String>, target_version: u32 }`
    - `SkillImportDir { src_dir: PathBuf, layer: AssetLayer, project_id: Option<String> }`
    - `SkillSetScriptTrust { skill_id: String, layer: AssetLayer, project_id: Option<String>, trusted: bool }`
    - `SkillListForContext { project_id: Option<String>, bot_id: Option<String>, run_id: Option<String>, bundle_hash: Option<String> }`
    - `SkillRead { skill_id: String, subpath: Option<String>, project_id: Option<String>, caller_id: Option<String>, bundle_hash: Option<String> }`
    - `CapabilityBindingUpsert(CapabilityBinding)`
    - `CapabilityBindingDelete { binding_id: String }`
    - `CapabilityBindingList { project_id: Option<String> }`
    - `CapabilityPreview { project_id: String, role: BotRole, bot_id: Option<String>, task_spec: Option<Box<TaskSpec>> }`
  - Scheduler, Reviews, Ratchets, Leases & Worker Runs:
    - `TaskUpsert(TaskSpec)` (extended with `description`, `lane`, `execution_mode`, `scope`, `write_allowlist`, `scenarios`, `prompt_override`, `skill_ops`, `ratchets`, `spec_key`, `race_engines`)
    - `TaskReviewSubmit { task_id: String, reviewer_id: Option<String>, winner_candidate: Option<String>, summary: String, findings: Vec<ReviewFinding> }` (replaces unstructured `TaskReviewVerdict`)
    - `TaskAdjudicateFinding { task_id: String, round: u32, finding_index: usize, adjudication: FindingAdjudication, note: Option<String> }`
    - `TaskRunRatchets { task_id: String }`
    - `WorkerRunList { project_id: Option<String>, task_id: Option<String>, status: Option<WorkerRunStatus>, limit: Option<usize> }`
    - `WorkerRunGet { run_id: String }`
    - `WorkerRunCancel { run_id: String }`
    - `WorkerTerminalAttach { run_id: String, cols: u16, rows: u16 }`
    - `ScopeLeaseList { project_id: Option<String> }`
- **Added `IpcEvent` Variants**:
  - `TaskUpdated(BlackboardTask)`
  - `WorkerRunUpdated(WorkerRunRecord)`
  - `WorkerSnapshot { run_id: String, task_id: String, cols: u16, rows: u16, vt_replay: Vec<u8> }`
  - `WorkerOutput { run_id: String, task_id: String, seq: u64, data: Vec<u8> }`
  - `SchedulerNotice { project_id: String, task_id: Option<String>, code: String, message: String }`

### 6.2 MCP Tools (`crates/swarmoo-mcp/src/lib.rs` — 17 Tools)

1. **`skill_list`** *(NEW)*: Lists active `always` and `on_demand` **Skills** available to the calling **Worker** / **Bot** (`SWARMOO_BUNDLE_HASH` pinned when present), including 1-line `description`, `references` paths, and `scripts` paths.
2. **`skill_read`** *(NEW)*:
   - Input schema: `{ "skill_id": string, "subpath"?: string }` (defaults `subpath` to `"SKILL.md"`).
   - Pulls full `SKILL.md` or `references/<file>` / `scripts/<file>` content on demand and increments `skill_telemetry`.
3. **`task_create`** *(UPDATED)*: Adds optional `description`, `lane` (`"fast"|"standard"|"full"`), `execution_mode` (`"single"|"race"`), `scope`, `write_allowlist` (`string[]`), `scenarios` (`string[]`), `prompt_override`, and `spec_key`.
4. **`task_review`** *(UPDATED)*:
   - Input schema: `{ "task_id": string, "summary": string, "winner_candidate"?: "a"|"b", "findings": [{ "severity": "blocker"|"nit", "file"?: string, "line"?: integer, "rationale": string }] }`.
   - Enforces `file` + `line >= 1` + `rationale` on every `"blocker"`.
5. **`task_list`** *(UPDATED)*: Adds optional `lane` filter and returns `lane`, `scope`, `active_run_ids`, `review_rounds`, and `review_reports` summary.
6. Existing 12 tools (`project_list`, `bb_get`, `bb_cas_set`, `bb_search`, `inbox_send`, `inbox_list`, `inbox_ack`, `chat_post`, `chat_list`, `bot_list`, `bot_spawn`, `task_submit_pow`) route directly to `IpcRequest` via `RequestContext` without `CollabOp`.

### 6.3 CLI Subcommands (`crates/swarmoo/src/main.rs`)

```text
swarmoo skill list [--project <id>]
swarmoo skill read <skill_id> [--path <subpath>] [--project <id>]
swarmoo skill save <skill_id> --file <path> [--layer global|project] [--project <id>] [--note <msg>]
swarmoo skill import <src_dir> [--layer global|project] [--project <id>]
swarmoo skill trust <skill_id> --approve|--revoke [--layer global|project] [--project <id>]
swarmoo skill delete-override <skill_id> [--layer global|project] [--project <id>]
swarmoo skill versions <skill_id> [--layer global|project] [--project <id>]
swarmoo skill rollback <skill_id> --version <N> [--layer global|project] [--project <id>]

swarmoo prompt list [--project <id>]
swarmoo prompt get <prompt_id> [--project <id>] [--version <N>]
swarmoo prompt save <prompt_id> --file <path> [--layer global|project] [--project <id>] [--note <msg>]
swarmoo prompt delete-override <prompt_id> [--layer global|project] [--project <id>]
swarmoo prompt versions <prompt_id> [--layer global|project] [--project <id>]
swarmoo prompt rollback <prompt_id> --version <N> [--layer global|project] [--project <id>]

swarmoo scenario list [--project <id>]
swarmoo scenario get <scenario_id> [--project <id>]
swarmoo scenario save <scenario_id> --file <path> [--layer global|project] [--project <id>]
swarmoo scenario delete-override <scenario_id> [--layer global|project] [--project <id>]
swarmoo scenario versions <scenario_id> [--layer global|project] [--project <id>]
swarmoo scenario rollback <scenario_id> --version <N> [--layer global|project] [--project <id>]

swarmoo capability bind --scope global|project|role|bot|task [--scope-id <id>] [--project <id>] \
    [--prompt <id>] [--scenario <id>...] [--add-skill <id>[:always|on_demand][@vN]...] [--disable-skill <id>...]
swarmoo capability bindings [--project <id>]
swarmoo capability unbind <binding_id>
swarmoo capability preview --project <id> [--role worker|reviewer|planner|admin] [--bot <id>] [--task <id>]

swarmoo task create --title <t> [--description <d>] [--lane fast|standard|full] [--race] \
    [--scope <s>] [--allow <glob>...] [--dep <task_id>...] [--scenario <id>...] [--spec-key <k>] [--project <id>]
swarmoo task review --task <id> --summary <s> [--winner a|b] \
    [--blocker "<file>:<line>:<rationale>"...] [--nit "<rationale>"...]
swarmoo task adjudicate --task <id> --round <r> --index <i> --accept|--drop [--note <msg>]
swarmoo task ratchets --task <id>

swarmoo worker list [--project <id>] [--task <id>] [--status <st>]
swarmoo worker get <run_id>
swarmoo worker logs <run_id> [--follow]
swarmoo worker cancel <run_id>
```

### 6.4 Local Web Debug API (`127.0.0.1:7788`) Endpoints (`debug_api.rs` & `docs/api.md`)

Bound strictly to `127.0.0.1` (`AGENTS.md` Rule #3), CORS disabled unless opted in:

| Method & Path | Purpose & Key Request/Response Contract |
| --- | --- |
| `GET /api/v1/capabilities` | Query `?kind=prompt\|skill\|scenario&project_id=...&q=...` (fast in-memory token filter when `q` is non-empty). Returns unified asset summaries + hit telemetry + `script_trust`. |
| `GET /api/v1/capabilities/:kind/:id` | Fetch full `PromptAsset`, `SkillAsset`, or `ScenarioAsset` (`?project_id=...&version=latest\|<N>`). |
| `PUT /api/v1/capabilities/:kind/:id` | Save `Global` or `Project` asset (`{ layer, project_id?, content, note? }`), minting `@vN`. Returns `200` with saved asset (`400` on invalid YAML frontmatter). |
| `DELETE /api/v1/capabilities/:kind/:id` | Delete `Global` or `Project` override (`?layer=global\|project&project_id=...`). |
| `GET /api/v1/capabilities/:kind/:id/versions` | List append-only `CapabilityVersionRecord` snapshots (`?layer=...&project_id=...`). |
| `POST /api/v1/capabilities/:kind/:id/rollback` | Body `{ layer, project_id?, target_version }`. Appends new snapshot `v(N+1)` restoring `vK`. |
| `POST /api/v1/capabilities/skills/import` | Body `{ src_dir, layer, project_id? }`. Imports external `SKILL.md` folder; marks `scripts/` `untrusted`. |
| `POST /api/v1/capabilities/skills/:id/trust` | Body `{ layer, project_id?, trusted: bool }`. Human script-trust gate toggle. |
| `POST /api/v1/capabilities/skills/:id/read` | Body `{ subpath?, project_id?, bundle_hash?, caller_id? }`. Exercises `skill_read` & increments `hit_count`. |
| `GET /api/v1/capabilities/bindings` | List 4-layer `CapabilityBinding` rows (`?project_id=...`). |
| `POST /api/v1/capabilities/bindings` | Upsert a `CapabilityBinding` across `Global`, `Project`, `Role`, `Bot`, or `Task`. |
| `DELETE /api/v1/capabilities/bindings/:id` | Delete a `CapabilityBinding`. |
| `POST /api/v1/capabilities/preview` | Body `{ project_id, role, bot_id?, task_spec? }`. Returns `{ bundle: ResolvedCapabilityBundle, hot_context_md: String, estimated_tokens: usize, budget_tokens: usize }`. |
| `POST /api/v1/projects` | Upserts **Project** WITHOUT auto-spawning an `Admin Bot` (`optional spawn_admin: bool`, default `false`). |
| `POST /api/v1/tasks` / `GET /api/v1/tasks` | Extended with `lane`, `execution_mode`, `scope`, `write_allowlist`, `scenarios`, `ratchets`, `spec_key`, `race_engines`. Returns `400 invalid_dag_cycle` on DAG cycles and `400 spec_required_for_full_lane` on missing Lane C spec. |
| `POST /api/v1/tasks/:id/review` | Structured review `{ summary, winner_candidate?, findings: [...] }`. Rejects invalid `BLOCKER` with `400 invalid_blocker_finding`. |
| `POST /api/v1/tasks/:id/findings/:round/:idx/adjudicate` | Body `{ adjudication: "accept"\|"drop", note? }`. Adjudicates `BLOCKER` and auto-completes task if 0 active `BLOCKER`s remain. |
| `POST /api/v1/tasks/:id/ratchets/run` | Manually trigger trusted Daemon **Ratchets** for a task worktree and return `Vec<RatchetResult>`. |
| `GET /api/v1/workers` / `GET /api/v1/workers/:run_id` | List / inspect headless `WorkerRunRecord`s (`cli_session_id`, `bundle_hash`, `tokens`, `status`). |
| `GET /api/v1/workers/:run_id/terminal` | Returns read-only `BotTerminalView` (`screen`, `lines`, `ansi_replay`) projected from headless NDJSON output! |
| `POST /api/v1/workers/:run_id/cancel` | Process-group cancels an in-flight `WorkerRun` (`200`). |
| `GET /api/v1/leases` | Lists active `ScopeLeaseRecord`s (`?project_id=...`). |

*(Clean-break rule: legacy `/api/v1/prompts*` routes are deleted outright and return `404 Not Found`; `docs/api.md` and `debug_api_contract.rs` document and test `/api/v1/capabilities/*` exclusively.)*

### 6.5 Desktop GUI Design (`crates/swarmoo-gui`)

Top-level `NavTab` remains unchanged and minimal: **`Projects | Bots | Chat | Kanban | Inbox | Settings`**.

1. **`Settings -> Capabilities` (`SettingsSubTab::Capabilities`, replacing `SettingsSubTab::Prompts`)**:
   - Sub-segmented switch: **`Skills | Prompts | Scenarios`** + instant filter bar + Layer filter (`All | Builtin | Global | Project`).
   - **`Skills` Sub-View**:
     - Left list: Skill cards showing `id`, layer badge (`Builtin` / `Global` / `Project`), default activation badge (`Always` vs `On-Demand`), progressive-disclosure telemetry (`<hit_count> pulls · last used <rel_time>`), and warning pill `Untrusted Scripts` when `scripts/` exists and `script_trust == Untrusted`.
     - Top action bar: `+ New Skill`, `Import Folder...` (native folder picker / path input calling `SkillImportDir`).
     - Right detail pane: Tabbed file inspector (`SKILL.md` editor with frontmatter form + `references/*` read-only preview + `scripts/*` code preview with explicit **`Trust Scripts` / `Revoke Trust`** human toggle), **`Version History (@v1..@vN)`** drawer with diff & 1-click **`Rollback to @vK`**.
   - **`Prompts` Sub-View**:
     - Built-in + custom Prompts (`admin`, `planner`, `worker`, `reviewer`, `final_reviewer`, custom `<id>`), structured frontmatter controls (`Model Slot`, `Read-Only` lock badge, `Allowed Tools` checkboxes), markdown body editor (highlighting that frontmatter is stripped before injection), `Reset Override`, and `@vN` version history + rollback.
   - **`Scenarios` Sub-View**:
     - Reusable bundles configuring `Default Risk Lane` (`Fast` / `Standard` / `Full`), optional `Prompt Override`, `Skill` chips (`Add Always`, `Add On-Demand`, `Disable`, `@vN` pin selector), and trusted `Ratchets` command table (`id`, `command`, `timeout_secs`), plus `@vN` version history + rollback.
2. **Contextual Chip Bindings & Effective Context Preview**:
   - **Projects View**: Project create/edit form removes mandatory Admin auto-spawn (optional checkbox `"Spawn resident Admin Bot"`, unchecked by default) and adds **Project Scenarios & Skills** chip bar + **`Preview Effective Context`** modal (calls `CapabilityPreview`, displaying resolved `RiskLane`, enforced `read_only`/`tools`, token gauge `estimated / budget`, and exact rendered `hot_context.md`).
   - **Bots View**: Resident PTY **Bot** spawn dialog lets users pick any `Prompt` + attach `Skill` chips (`@vN` or `latest`) + preview effective context.
   - **Kanban View**:
     - Task composer & detail drawer add: **Risk Lane** selector (`Fast | Standard | Full`), **`Race (2 Engines)`** toggle (when `Full`), **`Scope`** & **`Write Allowlist`** glob chips, **`Spec Key`** picker (when `Full`), and **`Scenarios` / `Skills`** chips + `Preview Effective Context`.
     - Task detail drawer shows:
       - **DAG Dependencies**: clickable upstream/downstream task pills showing why a `Blocked` task is waiting.
       - **Active / Historical Worker Runs**: engine badge, role (`Implementer`, `Candidate A/B`, `Reviewer`), `cli_session_id`, live read-only **Client Terminal** canvas streaming `WorkerOutput`, and **`Cancel Run`** button.
       - **Daemon Ratchets**: green/red exit badges + expandable stdout summary.
       - **Structured Review Findings**: separates **`BLOCKER`** cards (`file:line` + rationale + **`Accept`** / **`Drop`** adjudication buttons) from collapsible **`NIT`** notes.

---

## Section 7: Vertical Implementation Plan

Implementation is partitioned into **4 vertical Waves**. Within each Wave, parallel tickets own **strictly disjoint file sets** so parallel swarm workers never collide. Every build/test command runs on `mac-host` (`cargo-reclaim . --all --yes` before builds; `ulimit -n 4096 && cargo test --workspace --offline --quiet` per `AGENTS.md` Rule #2 — never leaving Linux `target/` artifacts).

### Wave 1: Core Clean-Break Types, SQLite Schema v2 & Pure Capability Library

*(Compile boundary rule: during Waves 1 and 2A/2B, `crates/swarmoo-prompts` remains temporarily listed in root `Cargo.toml` alongside the new `crates/swarmoo-capabilities` crate so each crate compiles and passes scoped `cargo test -p <crate> --offline` gates independently; Ticket 2C deletes `crates/swarmoo-prompts/**` when `swarmoo-daemon` switches over, and full `cargo test --workspace --offline --quiet` runs from Wave 3 onward.)*

#### Ticket 1A — Core Domain & Unified IPC Schema (Sequential Foundation)
- **Owned Files**:
  - `Cargo.toml` (add `crates/swarmoo-capabilities` to `[workspace.members]` & `[workspace.dependencies]`; retain `swarmoo-prompts` until Ticket 2C)
  - `crates/swarmoo-core/src/{domain.rs,ipc.rs,ops.rs,paths.rs,config.rs,lib.rs}`
  - `crates/swarmoo-core/tests/**` (`domain_contract.rs`, `ipc_transport.rs`)
- **Deliverables**: Remove `BotRole::Human`; delete duplicate `CollabOp` & `PostFilter`, replacing `ops.rs` with `RequestContext`; collapse `BindOp` to `{Add, Disable}`; use `project_id: String` (`""` for global) on `CapabilityBinding`; add all Section 2.1 domain structs and Section 6.1 `IpcRequest`/`IpcResponse`/`IpcEvent` variants; add `skills_dir`, `scenarios_dir`, `bundles_dir`, `versions_dir`, `worker_logs_dir` to `SwarmooPaths`; update `crates/swarmoo-core/tests/**`.
- **Compile & TDD Gate (`mac-host`)**: `ulimit -n 4096 && cargo test -p swarmoo-core --offline --quiet`
  - Unit & contract tests verifying `BotRole` serialization rejects `"human"` while `RequestContext` maps human fallback to `sender_id = "human"` (`PRIORITY_HUMAN`).
  - `RiskLane` ordering (`Fast < Standard < Full`) and serde round-trips for all new `IpcFrame` variants.

#### Ticket 1B — SQLite Store Schema v2 & Scheduler/Capability Persistence (Parallel after 1A)
- **Owned Files** *(100% disjoint from 1C)*:
  - `crates/swarmoo-store/src/{schema.rs,records.rs,lib.rs}`
  - `crates/swarmoo-store/src/{capabilities.rs,scheduler_store.rs}` *(new)*
  - `crates/swarmoo-store/tests/**`
- **Deliverables**: Bump `SCHEMA_VERSION = 2`; implement `migrate_v1_to_v2` transaction; CRUD for extended `blackboard_tasks` (without `reviewer_bot_id` in fresh `INIT_SQL`), `worker_runs`, `scope_leases`, `capability_bindings` (`project_id TEXT NOT NULL DEFAULT ''` enforcing `UNIQUE(project_id, scope_kind, scope_id)` even for global scope), `skill_script_trust`, and `skill_telemetry`; crash-recovery reconciliation helper.
- **Compile & TDD Gate (`mac-host`)**: `ulimit -n 4096 && cargo test -p swarmoo-store --offline --quiet`
  - Migration test opening a real `v1` SQLite fixture (containing tasks, bots including legacy `'human'`, blackboard entries) and asserting lossless upgrade to `v2` (`PRAGMA user_version == 2`, `'human'` bot purged, existing tasks default to `lane = standard`).
  - Duplicate global `CapabilityBinding` upsert uniqueness test (`project_id == ""`), atomic `skill_telemetry` hit counter increments, and `skill_script_trust` digest invalidation tests.

#### Ticket 1C — Pure `swarmoo-capabilities`, Built-In Assets & Priority-Budgeted Hot Memory (Parallel after 1A)
- **Owned Files** *(100% disjoint from 1B; zero `swarmoo-store` dependency)*:
  - Create `crates/swarmoo-capabilities/Cargo.toml` (depends ONLY on `swarmoo-core` + workspace serde/yaml/sha2/zip/walkdir) & `crates/swarmoo-capabilities/src/{lib.rs,asset.rs,merge.rs,version.rs,import.rs,builtins.rs,template.rs}`
  - `crates/swarmoo-capabilities/tests/**`
  - `assets/prompts/{admin.md,planner.md,worker.md,reviewer.md,final_reviewer.md,sleepytoken_picker.md,memory_compactor.md}`
  - `assets/skills/{check-changed,deslop,tdd-seam,adversarial-review}/SKILL.md`
  - `assets/scenarios/{bugfix-fast.yaml,feature-standard.yaml,critical-full.yaml}`
  - `crates/swarmoo-memory/src/lib.rs` & `crates/swarmoo-memory/tests/**`
- **Deliverables**: Pure filesystem `CapabilityLibrary` module (fast in-memory `list_assets` filtering, frontmatter validator & stripper, 4-layer deterministic merge engine taking `&[CapabilityBinding]` + pre-run `.swarmoo/ratchets.yaml` freezing + immutable `~/.swarmoo/bundles/<sha256>.json` pinner, append-only `@vN` snapshots & rollback, symlink-safe external `SKILL.md` importer returning `scripts_tree_sha256`, path-traversal-safe `read_skill_file`); 5-priority **Hot Memory** compiler with reserved `on_demand` index slice.
- **Compile & TDD Gate (`mac-host`)**: `ulimit -n 4096 && cargo test -p swarmoo-capabilities -p swarmoo-memory --offline --quiet`
  - 4-layer merge matrix tests (`Global -> Project + 2 Scenarios -> Role/Bot -> Task`): verifies `BindOp::Add` overrides inherited mode/`@vN`, `BindOp::Disable` at Task removes Global `Always` skill, `Scenario` composition takes `max(RiskLane)` and frozen deduplicated `Ratchets` union, `Reviewer` forces `read_only = true` even if overridden, and raw `---` YAML frontmatter never appears in `prompt_body` or `hot_context.md`.
  - Append-only rollback test (`v1 -> v2 -> rollback(v1)` creates `v3` equal to `v1` while `@v2` pin still resolves `v2`).
  - External import test importing `3rd/orca-flow` (`SKILL.md` + `references/worker-rules.md` + `scripts/flow.py`): verifies `scripts_tree_sha256` is emitted, symlink traversal outside `src_dir` is rejected, and `read_skill_file("orca-flow", Some("../prompts/worker.md"))` fails with path traversal error.
  - Hot Memory budget test proving large `Always` skills truncate cleanly without starving the `on_demand` 1-line index.

---

### Wave 2: Dual-Track Headless Adapters & Decomposed Deterministic Scheduler

#### Ticket 2A — Headless CLI Launch Plans & Stream-JSON Normalizer (Parallel)
- **Owned Files** *(100% disjoint from 2B)*:
  - `crates/swarmoo-cli-adapter/src/headless.rs` *(new)*
  - `crates/swarmoo-cli-adapter/src/{profile.rs,lib.rs}`
  - `crates/swarmoo-cli-adapter/tests/**`
- **Deliverables**: `CliCapabilities::supports_headless`; `build_worker_launch_plan` for `claude` (`--permission-prompts none`, `--permission-mode auto` in `Tiered`), `codex` (strict pre-`resume` flag placement, native `--effort`), and `agy` (`--mode auto` for writable `Tiered`, `--mode plan` without `--sandbox` + scoped read-only `permissions.allow` including `skill list`/`skill read` for `Reviewer`), plus `extra_read_dirs` (`--add-dir <wt_b>`) for `RaceJudging`; `parse_stream_json_line` NDJSON event normalizer.
- **Compile & TDD Gate (`mac-host`)**: `ulimit -n 4096 && cargo test -p swarmoo-cli-adapter --offline --quiet`
  - Exact argv/env/`agy_settings.json` snapshot tests for `claude`, `codex`, and `agy` across `(Implementer, Reviewer, RaceFinalReviewer) x (Fresh, Resume) x (Tiered, Yolo)`.
  - Golden NDJSON fixture tests parsing real captured `claude --output-format stream-json`, `codex exec --json`, and `agy --output-format stream-json` transcripts into `SessionStarted`, `ToolCall`, `TokenUsage`, `RateLimited`, and `TurnCompleted`.

#### Ticket 2B — `WorkerBackend`, `RatchetExecutor` & `ScopeLeaseTable` Deep Modules (Parallel)
- **Owned Files** *(100% disjoint from 2A)*:
  - `crates/swarmoo-daemon/src/{worker_runner.rs,ratchet.rs,lease.rs}` *(new standalone modules wired in 2C)*
- **Deliverables**: `WorkerBackend` seam (`NativeWorkerBackend` with Unix `setpgid`/`killpg` & Windows Job Object + `ScriptedWorkerBackend`); `WorkerLogProjector` feeding read-only `swarmoo_vt::Terminal`; `RatchetRunner` seam (`NativeRatchetRunner` + `ScriptedRatchetRunner`) executing frozen `bundle.ratchets`, scanning both path args and relative `.swarmoo/skills/<id>/scripts` shell tokens against `skill_script_trust`, and enforcing unconditional `.swarmoo/**` write protection + non-Git pre/post file snapshot `write_allowlist` verification; deterministic `ScopeLeaseTable`.
- **Verification**: Unit tests inside `worker_runner.rs`, `ratchet.rs`, and `lease.rs` executed as part of Ticket 2C's `swarmoo-daemon` crate gate (`ScopeLeaseTable` overlap matrix, Unix grandchild `killpg` termination within `2s`, untrusted relative/absolute skill script block, `.swarmoo/**` write tampering rejection, non-Git allowlist diff).

#### Ticket 2C — Deterministic `Scheduler`, `DaemonCore` Decomposition & `Notify` Loop (Integrates 2A + 2B)
- **Owned Files**:
  - `Cargo.toml` & `crates/swarmoo-daemon/Cargo.toml` (delete `crates/swarmoo-prompts/**` and switch `swarmoo-daemon` to `swarmoo-capabilities`)
  - Delete `crates/swarmoo-daemon/src/engine.rs`
  - Create `crates/swarmoo-daemon/src/{core.rs,scheduler.rs,bot_hub.rs,collab.rs}`
  - Update `crates/swarmoo-daemon/src/{bot_session.rs,server.rs,harness.rs,lib.rs}` (and minimal compile adaptation in `crates/swarmoo-daemon/src/debug_api.rs` removing deleted `Prompt*`/`TaskReviewVerdict` variants so `swarmoo-daemon` compiles cleanly before Ticket 3B adds full new REST routes)
  - `crates/swarmoo-daemon/tests/daemon_seam.rs`
- **Deliverables**: Full Section 4 `Scheduler` state machine (including 1x Ratchet auto-repair across Lanes A/B/C `Single`, 1x Reviewer missing-verdict auto-resume -> `Escalated`, Track-1 vs Track-2 `TaskSubmitPow` routing into `Ratcheting`, `RaceJudging` dual-worktree `extra_read_dirs` + `WorktreeManager::teardown` + `is_git_repository && has_git_head_commit` check); dynamic `EngineRouter` (`OsCliProbe` + `StaticCliProbe`); removal of mandatory `Admin Bot` auto-spawn; removal of stdout `extract_error_fingerprint` breaker; event-driven `tokio::sync::Notify` + `3s` maintenance timer in `server.rs`; updated `daemon_seam.rs`.
- **Compile & TDD Gate (`mac-host`)**: `ulimit -n 4096 && cargo test -p swarmoo-daemon --lib --test daemon_seam --offline --quiet`
  - **DAG**: cycle `A -> B -> C -> A` rejected with `invalid_dag_cycle`; diamond `A -> {B, C} -> D` keeps `B, C, D` `Blocked`, dispatches `B` & `C` in parallel when `A` finishes (disjoint scopes), and dispatches `D` immediately when both complete.
  - **Lanes A/B/C & Anti-Wedge**: 1x Ratchet repair resumes `cli_session_id` across Lanes A/B/C `Single`; Reviewer exiting `0` without `task_review` auto-resumes once (`attempt 1 -> 2`) and escalates + releases `ScopeLease` if omitted again; valid `BLOCKER` resumes Implementer, round-2 persistent `BLOCKER` escalates, Human `Drop` completes immediately, `NIT` never blocks; `Race` creates 2 Worktrees, mounts both for `FinalReviewer`, merges winner, and tears down loser via `WorktreeManager::teardown`.

---

### Wave 3: MCP, CLI, Local Web Debug API & Desktop GUI (`AGENTS.md` 3-Way Sync)

#### Ticket 3A — MCP Server, CLI & TUI Adaptation (Parallel)
- **Owned Files** *(100% disjoint from 3B)*:
  - `crates/swarmoo-mcp/src/lib.rs` & `crates/swarmoo-mcp/tests/**` (`mcp_server.rs`)
  - `crates/swarmoo/src/main.rs` & `crates/swarmoo/tests/**` (`e2e_blackbox.rs`)
  - `crates/swarmoo-tui/src/lib.rs` & `crates/swarmoo-tui/tests/**`
- **Deliverables**: 17-tool MCP server (`skill_list`, `skill_read`, updated `task_create`/`task_review`/`task_list`); `swarmoo skill|prompt|scenario|capability|worker|task` CLI subcommands; `swarmoo tui` read-only **Worker Run** output viewer; migration of `mcp_server.rs` and `e2e_blackbox.rs` onto unified `IpcRequest`.
- **Compile & TDD Gate (`mac-host`)**: `ulimit -n 4096 && cargo test -p swarmoo-mcp -p swarmoo -p swarmoo-tui --offline --quiet`
  - End-to-end stdio JSON-RPC MCP tests for `skill_list` -> `skill_read` (asserting telemetry hit count increments and pinned `SWARMOO_BUNDLE_HASH` isolation) and structured `task_review` (`BLOCKER` vs `NIT`).
  - CLI blackbox round-trip integration tests for `swarmoo skill import`, `swarmoo capability preview`, `swarmoo task create --lane full --race`, and `swarmoo worker logs`.

#### Ticket 3B — Desktop GUI + Local Web Debug API + `docs/api.md` + Contract Tests (Atomic 3-Way Sync)
- **Owned Files** *(100% disjoint from 3A)*:
  - `crates/swarmoo-gui/src/{controller.rs,app.rs}` (plus any new view module under `crates/swarmoo-gui/src/`) & `crates/swarmoo-gui/tests/**` (`gui_contract.rs`)
  - `crates/swarmoo-daemon/src/debug_api.rs`
  - `docs/api.md`
  - `crates/swarmoo-daemon/tests/debug_api_contract.rs`
- **Deliverables**: `Settings -> Capabilities` (`Skills | Prompts | Scenarios`, instant filter bar, external folder import, script trust toggle, `@vN` history & rollback); Chip bindings + Effective Context Preview in Projects/Bots/Kanban; Kanban Risk Lane composer, read-only **Worker Run** terminal drawer, Ratchet badges, and `Accept/Drop` finding adjudication; all Section 6.4 REST endpoints on `127.0.0.1:7788` (deleting `/api/v1/prompts*` -> `404`); complete `docs/api.md` documentation; updated `gui_contract.rs` and comprehensive HTTP contract tests in `debug_api_contract.rs`.
- **Full Workspace Compile & TDD Gate (`mac-host`)**: `ulimit -n 4096 && cargo test --workspace --offline --quiet`
  - `crates/swarmoo-daemon/tests/debug_api_contract.rs` covering every `/api/v1/capabilities/*`, `/api/v1/workers/*`, `/api/v1/tasks/*` (DAG `400`, Lane C spec `400`, structured review `400`/`200`, adjudication `200`), `/api/v1/leases`, `404` on removed `/api/v1/prompts`, `GET /api.md` route parity, and `127.0.0.1`-only loopback binding check.
  - Headless `GuiController` contract tests (`gui_contract.rs`) verifying no auto-spawned Admin on project upsert, `SettingsSubTab::Capabilities`, Effective Context Preview state, Kanban Risk Lane filtering, Worker terminal frame ingestion, and `Accept/Drop` adjudication dispatch.

---

### Wave 4: Automated 10-Project Collaboration Test Suite, Docs Sync & `mac-host` Live 3-Engine Benchmark

#### Ticket 4A — Codified 10-Project Collaboration Suite (`ten_project_collab_suite.rs` + Live 3-Engine Runner) & `docs/ARCHITECTURE.md`
- **Owned Files**:
  - `crates/swarmoo-daemon/tests/ten_project_collab_suite.rs` *(new deterministic 10-project automated suite)*
  - `tests/e2e/ten_project_live.sh` *(new live 3-engine `mac-host` benchmark runner)*
  - `docs/ARCHITECTURE.md`
- **Pre-Build Hygiene on `mac-host`**:
  - Run `cargo-reclaim . --all --yes`, then `ulimit -n 4096 && cargo test --workspace --offline --quiet` and build native macOS binaries on `mac-host` (zero Linux `target/` artifacts).
- **Part 1 — Deterministic Automated 10-Project Collaboration Suite (`crates/swarmoo-daemon/tests/ten_project_collab_suite.rs`)**:
  - Runs automatically in `cargo test --workspace --offline --quiet` via `ScriptedPtyBackend` + `ScriptedWorkerBackend` + `ScriptedRatchetRunner` + `StaticCliProbe`, asserting end-to-end scheduling, collaboration, and capability invariants across all 10 canonical projects:
    1. **`project-1` (CPU/mem/macOS monitor)**: Lane A (`Fast`) single-task dispatch without auto-spawned Admin, frozen Daemon Ratchet execution, `.swarmoo/**` write protection, and completion.
    2. **`project-2` (Battery inspector)**: Directed Bot **Inbox** request/reply (`PRIORITY_HUMAN > PRIORITY_ADMIN > PRIORITY_WORKER`) and event wakeup delivery.
    3. **`project-3` (Directory stats)**: **Blackboard** CAS write (`expected_version`), conflict rejection, versioned read, and task artifact linkage.
    4. **`project-4` (Clipboard trimmer)**: Project **Chat** + `@Bot` doorbell wakeup routing (no CC wakeup noise) + multi-bot discussion convergence.
    5. **`project-5` (Process checker)**: Lane B (`Standard`) heterogeneous `Implementer` (`ClaudeCode`) + read-only `SpecialistReviewer` (`Codex`), including 1x Reviewer missing-verdict auto-resume anti-wedge check.
    6. **`project-6` (Disk alert)**: Track-1 resident PTY **Bot** coexistence, **Hot Handoff** context rotation, and priority event queue delivery.
    7. **`project-7` (Deduplicate lines)**: Structured `BLOCKER` (`file:line` + rationale) -> native `cli_session_id` resumed `Rework` -> round-2 re-verify to `Done` (plus `NIT` non-blocking and Human `Drop` adjudication).
    8. **`project-8` (Sysinfo Markdown)**: True Task DAG (`T1 || T2 -> T3`) with 2 parallel **Workers** on disjoint `write_allowlist` **Scope Leases**, conflicting-scope serialization check, and `Notify`-driven instant downstream unblock.
    9. **`project-9` (SHA-256 tool)**: Lane C (`Full` + `Race`) with `spec_key` gate, 2 isolated Git **Worktrees** (`ClaudeCode` vs `Agy`), dual Ratchets, `FinalReviewer` (`Codex`) auditing both `wt-a` and `wt-b` via `extra_read_dirs`, winner selection, and loser `WorktreeManager::teardown`.
    10. **`project-10` (Cross-project aggregator for `project-1..9`)**: Cross-project discovery (`project_list`), cross-project `@<proj>:<bot>` / Inbox aggregation, 4-layer `Prompt` + `Skill` + `Scenario` merge, external `3rd/orca-flow` import & script-trust gate, `on_demand` `skill_read` hit telemetry, and `2,500`-token **Hot Memory** budget enforcement.
- **Part 2 — Live 3-Engine `mac-host` 10-Project Execution (`tests/e2e/ten_project_live.sh`)**:
  - Drives a live `swarmoo daemon` (`127.0.0.1:7788`) on `mac-host` against `/Users/dfbb/Sites/agents/tmp/ten-project-v2/` using real installed `claude 2.1.352`, `codex 0.180.0`, and `agy 1.6.4` across all 10 projects (`project-1..project-10`), plus native macOS GUI visual check of `Settings -> Capabilities` and Kanban Worker Terminal / Review Adjudication.
  - Emits a structured JSON + Markdown verification report capturing per-project dispatch latency, 4-layer binding resolution hashes, `skill_read` hit telemetry, **Hot Memory** token counts, Daemon **Ratchet** exit codes, and heterogeneous review/rework pass rates.
