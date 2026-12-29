# Swarmoo Multi-Agent Orchestration Strategies Specification

- **Status**: Finalized Clean-Slate Production Specification (Post-Dual-Review Revision)
- **Baseline Commit**: `23bb6b8`
- **Governing ADRs**: [ADR-0001](adr/0001-pure-rust-vte-terminal.md), [ADR-0002](adr/0002-deterministic-scheduler-and-risk-lanes.md), [ADR-0003](adr/0003-dual-track-pty-bot-and-headless-worker.md), [ADR-0004](adr/0004-unified-filesystem-prompt-skill-scenario-library.md), [ADR-0005](adr/0005-unified-teamwork-engine-goal-alias-and-external-artifacts.md), [ADR-0006](adr/0006-dual-layer-handoff-and-clean-room-multi-layer-audit.md)
- **Domain Vocabulary**: [`GLOSSARY.md`](../GLOSSARY.md)
- **Repository Invariants**: [`AGENTS.md`](../AGENTS.md)

---

## Problem Statement

Swarmoo's deterministic **Scheduler** already executes single tasks cleanly across `Fast`, `Standard`, and `Full` **Risk Lanes** with **Scope Leases**, trusted **Ratchets**, and single-round heterogeneous review. However, real engineering work frequently exceeds what a single task or a single context window can accomplish reliably:

1. **Hard localized problems stall or regress in one-shot execution**: A single rework cap (`round <= 2`) cannot drive iterative adversarial convergence on subtle algorithms, concurrency bugs, or competing designs, and single-pass execution lacks plateau detection or best-branch preservation when retries spin in place.
2. **Parallel multi-slice work lacks structured peer coordination and stall recovery**: Submitting independent Kanban tasks today leaves parallel **Workers** with no dedicated structured coordination bus separate from human **Chat**, no cross-project fair-share pool bound for a swarm group, and no deterministic recovery when a **Worker** ignores a directed `@mention`, idles with unfinished work, or hits an unreachable dead-end DAG.
3. **Long-horizon multi-day objectives suffer context rot, silent drift, and self-review bias**: Keeping one **Worker** session alive across hours or days exhausts context windows, loses original constraints, tempts the author to skip or delete pre-existing tests to appear green, and lets unverified LLM summaries fabricate completed progress.
4. **Users want both multi-milestone Teamwork and single-objective Goal entry without operational complexity**: Operators need one reliable autonomous runtime that survives daemon restarts, rate-limit exhaustion, human steering mid-flight, and safe branch landing without polluting their Git working tree or leaking secrets.

---

## Solution

Swarmoo introduces a pure-Rust, Daemon-governed **Orchestration Run** engine built directly atop its existing deterministic **Scheduler**, **WorkerBackend**, **RatchetExecutor**, **ScopeLeaseTable**, **CapabilityLibrary**, and SQLite WAL store. It provides four user-facing orchestration entry points backed by three cohesive deterministic strategies:

1. **Boost**: Multi-round adversarial convergence (`Generating -> VerifyingL1 -> Challenging -> Improving -> Verifying`) with optional parallel candidate exploration (`explore_candidates` up to `3`), fast-fail Layer 1 gating before spending Challenger tokens, strict convergence on `0` active Challenger `BLOCKER`s plus `100%` Layer 1 pass, `diff_digest` plateau detection, and best-verified-branch preservation on budget stops.
2. **Swarm**: Cycle-checked parallel task DAG execution with disjoint **Scope Lease** ownership, a fair-share bounded **Worker** pool that never starves other **Projects**, a dedicated typed **Swarm Bus** (monotonic `#seq`, channels, directed mentions, explicit `ack`), and a 100% deterministic Daemon Stall Monitor.
3. **Teamwork**: Multi-day persistent autonomous development combining static DAG start, automatic Planner decomposition, controlled dynamic replanning (with `Completed`, `Running`, and `Auditing` **Milestones** protected, monotonic security floors enforced, and Planner-proposed shell commands gated via `ProposedRatchet` User **Inbox** approval), max 1-level Milestone execution composition (`SingleWorker | Boost | Swarm`), per-Milestone Git checkpoint commits on `swarmoo/orch/<run_id>`, six-trigger **Context Generation** rotation, verified Dual-Layer **Generation Handoffs**, and clean-room 3-layer **Independent Audits** (`DeterministicRatchet`, `SpecConformance`, `AdversarialAudit`) bound to immutable tree snapshots and Daemon-authenticated Worker provenance.
4. **Goal (direct alias of Teamwork)**: Normalizes directly into **Teamwork** (`entry_alias = "goal"`, zero duplicate engine), requiring at least one objective **Completion Criterion**, synthesizing a single **Milestone** by default (`auto_decompose: false`), and selecting `L1+L2` audits when `RatchetPass` is present or `L1+L2+L3` otherwise.

All orchestration state is authoritative in SQLite WAL v3, mirrored for human readability outside Git **Worktrees** under `~/.swarmoo/projects/<project_id>/orchestrations/<run_id>/`, crash-reconciled per phase on daemon boot, quota-resilient via **Hot Handoff** without burning generation/round budgets, controllable via `Pause`/`Resume` restoring the exact interrupted phase with human steering and budget top-up, and synchronized across CLI, 8 cohesive worker-safe `swarmoo-mcp` tools, Local Web Debug API (`127.0.0.1:7788` + `docs/api.md` + contract tests), Desktop GUI (`Kanban -> Tasks | Runs | Blackboard`), and read-only TUI panels.

---

## User Stories

### Orchestration Lifecycle & Strategy Selection

1. As a **Human Super-Bot**, I want to launch a **Boost** **Orchestration Run** against a hard localized problem, so that independent adversarial challenge and deterministic verification drive the solution to genuine convergence instead of stopping after a single pass.
2. As a **Human Super-Bot**, I want to optionally configure `explore_candidates` (from `1` up to `3`) on a **Boost** run in a Git **Project**, so that Swarmoo can explore parallel approaches in isolated **Worktrees**, verify each with Layer 1 checks, have an independent Challenger pick the strongest candidate, and tear down losing branches automatically.
3. As a **Human Super-Bot**, I want **Boost** to fast-fail Layer 1 failures back to `Improving` without wasting LLM tokens on a `Challenger`, and to converge only when active Challenger `BLOCKER`s equal zero and Layer 1 passes 100%, so that unchallenged edits or failing **Ratchets** can never slip through as `Completed`.
4. As a **Human Super-Bot**, I want **Boost** to detect consecutive rounds with identical `diff_digest` up to `plateau_limit` (default `2`) and enforce round/token/wall-clock budgets while preserving the best verified branch on `StoppedByLimit`, so that stuck loops halt deterministically without discarding verified progress.
5. As a **Human Super-Bot**, I want to launch a **Swarm** **Orchestration Run** with a task dependency DAG and disjoint file ownership, so that multiple headless **Workers** implement independent slices concurrently without clobbering each other's files.
6. As a **Human Super-Bot**, I want **Swarm** concurrency bounded by `min(global_max_concurrent_workers, swarm_max_parallel)` with cross-project fair-share scheduling, so that a large **Swarm** in one **Project** never starves tasks or runs in other **Projects**.
7. As a **Human Super-Bot**, I want **Swarm** runs to validate DAG acyclicity and valid relative `write_allowlist` paths upfront, so that cyclic graphs or path-traversal globs fail fast with clear `400` machine error codes before spawning any **Worker**.
8. As a **Human Super-Bot**, I want a dedicated **Swarm Bus** separate from human **Chat** with monotonic `#seq`, named channels, typed message kinds (`Assign`, `Progress`, `Done`, `Challenge`, `Handover`, `StallAlert`, `Escalation`), directed mentions, `reply_to_seq`, and explicit `ack`, so that peer **Workers** coordinate crisply without drowning human **Chat** in protocol traffic.
9. As a **Human Super-Bot**, I want a 100% deterministic Daemon Stall Monitor to detect unanswered `@mentions`, genuinely idle **Workers** with unfinished tasks (never falsely tripping on global-pool or lease waits), and dead-end DAGs, sending deduplicated nudges up to `max_stall_nudges` (default `2`) and cleanly reaping hung processes before any re-dispatch or User **Inbox** escalation.
10. As a **Human Super-Bot**, I want to launch a **Teamwork** **Orchestration Run** either with a static **Milestone** DAG or with an empty milestone list that triggers an automatic read-only Planner phase, so that I can choose between explicit plans and autonomous decomposition.
11. As a **Human Super-Bot**, I want to opt into `require_plan_approval: true` on **Teamwork** runs (default `false` auto-applies deterministically validated plans), so that high-stakes multi-day runs can wait for my explicit approval in User **Inbox** before executing.
12. As a **Human Super-Bot**, I want **Teamwork** to support controlled dynamic replanning (`ReplanProposal`) for pending/blocked **Milestones** while keeping `Completed` **Milestones** strictly immutable, protecting in-flight `Running`/`Auditing` **Milestones**, and forbidding security-floor downgrades, so that plans adapt safely without rewriting verified history or weakening audits.
13. As a **Human Super-Bot**, I want every Planner-proposed new shell verification command to become a `ProposedRatchet` requiring my explicit User **Inbox** approval (while non-shell **Completion Criteria** and pre-trusted **Ratchet** IDs auto-attach), so that untrusted LLM output can never execute arbitrary shell commands on my host.
14. As a **Human Super-Bot**, I want each **Teamwork** **Milestone** to compose at most one level of execution strategy (`SingleWorker`, `Boost`, or `Swarm`), with `Swarm` child milestones holding no parent coarse **Scope Lease** and integrating into a temporary milestone branch until parent audits pass, so that nested strategies neither self-deadlock nor pollute the run branch before audit approval.
15. As a **Human Super-Bot**, I want every completed **Teamwork** **Milestone** to record an irreversible Git checkpoint commit on the isolated branch `swarmoo/orch/<run_id>` (via a dedicated integration worktree), so that multi-day progress is safely checkpointed without touching my checked-out working tree.
16. As a **Human Super-Bot**, I want a **Goal** entry point (`swarmoo goal ...` / `POST /api/v1/goals` / `strategy: "goal"`) that normalizes directly into **Teamwork** with `entry_alias = "goal"`, requires at least one objective **Completion Criterion**, synthesizes a single **Milestone** by default (`auto_decompose: false`), and selects `L1+L2` audits when `RatchetPass` is present or `L1+L2+L3` otherwise, so that I get streamlined objective-driven runs with zero duplicate engine behavior.

### Context Generation Rotation & Dual-Layer Generation Handoff

17. As a **Human Super-Bot**, I want **Teamwork** to rotate **Context Generations** deterministically on six triggers—token ratio (`>= 70%` default), turn limit, per-generation wall-clock window, **Milestone** completion, manual `/rotate`, and same-generation consecutive no-progress stalls—while writing a terminal handoff on the final Milestone without burning an extra generation.
18. As a **Human Super-Bot**, I want authoritative orchestration state stored in SQLite WAL v3 and human-readable plan, handoff, and audit mirrors rendered deterministically outside the Git **Worktree** under `~/.swarmoo/projects/<project_id>/orchestrations/<run_id>/`, so that `git diff` stays spotless and executing **Workers** cannot tamper with handoff or audit records.
19. As a **Human Super-Bot**, I want every **Generation Handoff** split into an immutable Daemon-synthesized Deterministic Truth layer (goal, constraints, exact completed/remaining ID sets, git/ratchet ledger, SHA-256) and a bounded read-only Distiller layer (decisions, dead-ends, risks, next action), so that LLM distillation can never alter ground truth or drop constraints.
20. As a **Human Super-Bot**, I want secrets scrubbed via `swarmoo_core::redact_secrets` before first persistence (without corrupting 40-char Git SHAs or 64-char SHA-256 digests), and the Distiller layer token-budgeted and gracefully degradable to pure Deterministic Truth on timeout or failure, so that a slow or failing summarizer never blocks rotation or leaks credentials.
21. As a **Human Super-Bot**, I want a strict generation-entry validation fence checking SHA-256 integrity, exact completed/remaining partition against SQLite, preserved non-empty constraints, and zero secret patterns before entering a new **Context Generation**, so that corrupted or stale handoffs can never mislead a fresh **Worker**.
22. As a **Worker** starting a fresh **Context Generation**, I want a bounded projection of the verified **Generation Handoff** compiled at top priority in my **Hot Memory** (with full ledger queryable via MCP/CLI) without starving the `on_demand` **Skill** index or ever falling back to a handoff-less prompt, so that I immediately know immutable constraints, verified checkpoints, and the exact next seam.

### Independent Multi-Layer Audit & Security

23. As a **Human Super-Bot**, I want Layer 1 (`DeterministicRatchet`) to execute exclusively in the Daemon against the unmerged **Worktree** using each unit's exact baseline commit—enforcing `write_allowlist`, `.swarmoo/**` lock, `protected_paths` lock, canonical symlink containment, pre-existing test Anti-Tamper Guard, frozen **Ratchets**, and objective **Completion Criteria**—and fast-fail before spending any LLM audit tokens.
24. As a **Human Super-Bot**, I want Layer 1's Anti-Tamper Guard to block deletion or skip-marking (`#[ignore]`, `.skip(`, etc.) of pre-existing tests by default, while allowing an explicit `allow_test_modification: true` opt-out that automatically flags the test diff for Layer 3 (`AdversarialAudit`), so that **Workers** cannot game passing test suites.
25. As a **Human Super-Bot**, I want Layer 2 (`SpecConformance`) and Layer 3 (`AdversarialAudit`) to execute as separate clean-context (`resume_session_id = None`), strictly read-only, non-author **Workers** preferring heterogeneous engines (including headless `Agy` via CLI subcommands), bound to an immutable `(diff_digest, base_commit_sha, audit_config_version)` snapshot so stale or post-crash drifted trees can never be approved.
26. As a **Human Super-Bot**, I want the Daemon to authenticate every Worker submission using an ephemeral Daemon-minted capability token plus immediately persisted `cli_session_id` provenance—rejecting spoofed `caller_run_id`s, author `run_id`/`cli_session_id` reuse, non-read-only callers, wrong roles, or external Layer 1 submissions with `403 untrusted_audit_origin`—and requiring an authenticated human principal for all plan/ratchet approvals, finding adjudications, and User **Inbox** resolutions.
27. As a **Human Super-Bot**, I want any failed audit layer to hard-block **Milestone** completion (`BlockedByAudit`) until all required layers pass on the current tree or `max_audit_attempts` escalates to my User **Inbox** where I can inspect evidence, adjudicate (`Accept`/`Drop`) findings (always re-checking the single full completion gate), or steer rework.
28. As a **Human Super-Bot**, I want Swarmoo to never read, persist, or log OAuth tokens or API keys in worker logs, handoffs, audit reports, Swarm Bus messages, or SQLite records, and to keep the Local Web Debug API strictly bound to `127.0.0.1` with wildcard CORS disabled by default.

### Resilience, Failover, Steering & Delivery

29. As a **Human Super-Bot**, I want rate-limit or quota failover to execute as a **Hot Handoff** within the current **Context Generation** (emitting an isolated `Failover` snapshot when switching engines) without burning `max_generations`, `max_rounds`, or `audit_attempts`, so that transient provider quotas never penalize my orchestration budgets.
30. As a **Human Super-Bot**, I want a run to enter `Paused(QuotaExhausted)` preserving its exact interrupted phase and cursor when all candidate engines are rate-limited, and automatically resume into that exact phase when a reset window clears or immediately upon manual `Resume`.
31. As a **Human Super-Bot**, I want Daemon startup crash reconciliation to recover each interrupted phase safely—re-dispatching `Planning`, preserving dirty **Worktrees** with a fresh diff summary on `Running`, rolling forward or rolling back `Rotating` based on committed handoff persistence, re-checking `diff_digest` before resuming only unfinished layers on `Auditing` without burning `audit_attempts`, and reconciling idempotent Git checkpoint trailers—without legacy `Scheduler` wiping orchestration leases or hijacking orchestration tasks.
32. As a **Human Super-Bot**, I want to `Pause` any active run cleanly (preempting silent Workers immediately via process-group kill while preserving dirty **Worktrees** and the paused phase) and `Resume` from `Paused`, `Escalated`, or `StoppedByLimit` with optional steering notes, additional immutable constraints, and budget top-ups, while preventing plain `Resume` from bypassing unresolved `PendingRatchetApproval`.
33. As a **Human Super-Bot**, I want completed runs to land on `swarmoo/orch/<run_id>` with `merge_policy: keep_branch` plus a User **Inbox** `Deliverable` card by default, and to support opt-in `merge_policy: fast_forward_base` that automatically falls back to `keep_branch` (with a clear reason) if my base repo is dirty or diverged.

### Full-Stack Surfaces (CLI, MCP, Local Web Debug API, GUI, TUI)

34. As a CLI user, I want `swarmoo orchestrate ...` to manage full orchestration lifecycles (start, list, show, pause, resume, cancel, rotate, plan/audit/ratchet actions, handoffs, and **Swarm Bus**) and `swarmoo goal ...` as a concise entry alias creating normalized `Goal` runs managed via `swarmoo orchestrate`.
35. As an autonomous **Worker**, **Planner**, **Challenger**, or **Auditor**, I want 8 cohesive, worker-safe `swarmoo-mcp` tools (and matching CLI subcommands for headless `Agy`) enforcing my `bundle.policy.allowed_swarmoo_tools` and Daemon capability token, so that I can read state and submit plans, audits, and bus messages structurally without gaining human control privileges.
36. As an automation script or headless test harness, I want every orchestration GUI action mirrored 1:1 on the Local Web Debug API (`127.0.0.1:7788`), documented live at `GET /api.md`, and verified by automated HTTP contract tests.
37. As a Desktop GUI user, I want the existing `Kanban` tab to offer a clean 3-way **`Tasks | Runs | Blackboard`** segmented switch (preserving the 6-tab top navigation and existing Project Blackboard / Memory Search view), letting me launch runs, track milestones/generations/audit badges, inspect Dual-Layer Handoffs and **Swarm Bus** feeds, watch read-only **Worker** terminals, and pause/resume/steer runs without UI clutter.
38. As a TUI user, I want a read-only Orchestration Runs view alongside resident **Bot** PTYs and **Worker Run** streams, so that I can monitor multi-agent runs and **Swarm Bus** activity directly from a terminal session.
39. As a Swarmoo maintainer, I want all built-in orchestration **Prompts** (`challenger`, `spec_auditor`, `adversarial_auditor`, `handoff_distiller`, and updated `planner` v2) embedded inside the single self-contained binary, protected from accidental clobbering by generic `Reviewer` role bindings, and overridable via **CapabilityLibrary**.

---

## Implementation Decisions

### 1. Deep-Module Architecture, Seams & Two-Adapter Discipline

Swarmoo's orchestration strategies are implemented in pure original Rust inside the existing workspace crates with zero external orchestration libraries, frameworks, or delegated scripts. Applying deep-module design (`codebase-design`), all strategy state machines, generation rotation, handoff synthesis/validation, multi-layer audit gating, stall monitoring, and crash reconciliation sit behind one deep **`OrchestrationEngine`** module inside `swarmoo-daemon` rather than scattering logic across transport handlers or shallow per-strategy managers.

#### Deep-Module Seam & Adapter Matrix

Following the two-adapter seam discipline (*"one adapter means a hypothetical seam; two adapters means a real one"*), `OrchestrationEngine` introduces **zero new hypothetical trait ports**. Instead, it composes directly over `DaemonCore`'s existing highest seams and local-substitutable stores:

| Deep Module | Seam / Interface | Production Adapter | Deterministic Test Adapter | Dependency Category |
| :--- | :--- | :--- | :--- | :--- |
| `OrchestrationEngine` (with `Scheduler` in `swarmoo-daemon`) | `IpcRequest` / `IpcResponse` / `IpcEvent` via `DaemonCore::handle_request` + `Notify` / maintenance tick | Real `DaemonDeps` (`NativeWorkerBackend`, `NativeRatchetRunner`, `OsCliProbe`, `OsProbeEnv`) | Test `DaemonDeps` (`ScriptedWorkerBackend`, `ScriptedRatchetRunner`, `StaticCliProbe`, `FixtureProbeEnv`) | Deep orchestrator over existing 4-port seam |
| `WorkerBackend` (`swarmoo-daemon`) | `spawn(run_id, engine, plan) -> WorkerHandle` (with `tokio::select!` cancel/timeout preemption & pre-persistence redaction) | `NativeWorkerBackend` (headless Claude/Codex/AGY subprocess + redacted `.jsonl` log) | `ScriptedWorkerBackend` (deterministic event streams, rate-limit injection, silent-hang simulation, token counts, timeouts) | True external (Mock) |
| `RatchetExecutor` (`swarmoo-daemon`) | `execute_bundle_ratchets` + Layer 1 `AntiTamperGuard` + `CriterionEvaluator` | `NativeRatchetRunner` (Unix `killpg` / Win Job Object timeout) | `ScriptedRatchetRunner` (`enqueue_result` queue) | True external / OS process (Mock) |
| `CliInventoryProbe` & `ProbeEnv` (`swarmoo-daemon` / `swarmoo-quota`) | `installed_engines()`, `now_utc()`, quota snapshot probes | `OsCliProbe`, `OsProbeEnv` | `StaticCliProbe` (1/2/3-engine hosts), `FixtureProbeEnv` (controllable virtual clock & quota windows; `server.rs` uses `core.now_utc_ts()`) | True external / OS clock (Mock) |
| `SwarmooStore` (`swarmoo-store`) | SQLite WAL v3 transactional CRUD (per-op `SAVEPOINT` rollback) + chained `0/1 -> 2 -> 3` migration | `~/.swarmoo/swarmoo.db` | Tempdir SQLite file (real WAL v3 engine) | Local-substitutable |
| `CapabilityLibrary` (`swarmoo-capabilities`) | Embedded builtins + filesystem layers + immutable bundles (preserving specialized orchestration prompt IDs) | `~/.swarmoo/` + `<repo>/.swarmoo/` | Tempdir `SwarmooPaths` + embedded builtins | Local-substitutable |
| `WorktreeManager` (`swarmoo-worktree`) | Persistent integration worktrees (`orch-<run_id>`), child branch worktrees, trailer checkpoints, fast-forward/keep landing | Real `git` over Project repo | Real `git` over tempdir fixture repos | Local-substitutable |
| `ScopeLeaseTable` (`swarmoo-daemon`) | `try_acquire` / `release_for_task` / `hydrate` (shared between legacy Scheduler & OrchestrationEngine) | In-memory hydrated from SQLite `scope_leases` | Same implementation directly | In-process |
| Pure orchestration policy modules (`swarmoo-memory`, `swarmoo-core`, `swarmoo-daemon`) | `RotationEvaluator`, `HandoffBuilder`, `HandoffValidator`, `swarmoo_core::redact_secrets`, `AntiTamperGuard`, `CriterionEvaluator`, `SwarmStallDetector`, `MilestoneDagValidator` | Pure deterministic Rust functions & value types | Tested directly AND through `OrchestrationEngine` interface | In-process |

Key deepening payoffs (**Leverage** & **Locality**):
- **Distiller via `WorkerBackend`**: The bounded read-only `HandoffDistiller` executes as a standard headless `WorkerRun` (`role = HandoffDistiller`, `read_only = true`, `ModelSlot::AutomationSummarizer`, `handoff_distiller` **Prompt**) through `WorkerBackend`. Both success and failure/timeout graceful degradation are verified through `ScriptedWorkerBackend` with zero extra LLM adapter.
- **Deterministic Wall-Clock via `ProbeEnv`**: `server.rs` replaces `Utc::now().timestamp()` with `core.now_utc_ts()` (backed by `ProbeEnv::now_utc()`), so per-generation wall-clock triggers, Swarm Stall Monitor mention/idle timeouts, nudge cooldowns, and `QuotaExhausted` auto-resume timestamps are 100% deterministic with zero `sleep()` loops.
- **Preemptive Worker Cancellation & Event Loop**: Worker consumption wraps `handle.next_event()` inside `tokio::select!` alongside an immediate cancel/timeout notification channel, guaranteeing silent/hung Workers are reaped via `WorkerHandle::cancel()` (`SIGTERM -> 500ms -> SIGKILL`) and confirmed exited before any re-dispatch, while dropping stale completion callbacks via monotonic `attempt_epoch`.
- **In-Place Secret Redaction (`swarmoo_core::redact_secrets`)**: Instead of introducing a duplicate redactor module, `swarmoo_core::redact_secrets` is extended in-place to exempt pure lowercase hex Git SHA-1 (`^[0-9a-f]{40}$`) and SHA-256 (`^[0-9a-f]{64}$`) tokens from `LONG_TOKEN`, add a `contains_unredacted_secret` entry-validator helper, and scrub all Worker stdout/stderr lines **before** writing `worker_logs_dir/<run_id>.jsonl`, `WorkerRunRecord.error_summary`, `SwarmBusMessage`, or `IpcEvent`.
- **Strict Partition from Legacy Single-Task Scheduler**: Tasks created by an **Orchestration Run** (`blackboard_tasks.orchestration_run_id IS NOT NULL`) are owned exclusively by `OrchestrationEngine`. Legacy `Scheduler::dispatch_ready`, `land_completed_task_worktree`, `Kanban -> Tasks`, and legacy task mutation/review routes filter strictly on `orchestration_run_id IS NULL` (returning `409 managed_by_orchestration` on direct legacy mutation), while sharing the global `max_concurrent_workers` pool and `ScopeLeaseTable`.

---

### 2. Core Domain Model & Shared Types (`swarmoo-core`)

Every orchestration type lives in `swarmoo-core` with `#[serde(rename_all = "snake_case")]` and strictly adheres to `GLOSSARY.md` naming:

- **`OrchestrationStrategy`**: `Boost | Swarm | Teamwork` (public input DTO `OrchestrationStrategyInput` also accepts `Goal`, normalizing immediately at the entry interface into `OrchestrationStrategy::Teamwork` with `entry_alias = Some("goal")`).
- **`OrchestrationRunStatus`**: `Planning | AwaitingPlanApproval | Running | Rotating | Auditing | Paused | StoppedByLimit | Escalated | Completed | Cancelled`.
- **`PauseReason`**: `UserRequested | QuotaExhausted { resume_after_epoch_secs: Option<i64> } | PendingRatchetApproval`.
- **`StopReason`**: `MaxRoundsReached | PlateauDetected | MaxGenerationsReached | TokenBudgetExceeded | WallClockBudgetExceeded`.
- **`MilestoneStatus`**: `Blocked | Pending | Running | Auditing | BlockedByAudit | Completed | Escalated | Cancelled`.
- **`MilestoneExecutionMode`**: `SingleWorker | Boost | Swarm` (hard composition depth `<= 1`).
- **`AuditLayer`**: `DeterministicRatchet` (L1), `SpecConformance` (L2), `AdversarialAudit` (L3), `Challenge` (Boost Challenger).
- **`AuditSnapshotRef`**: `{ audited_diff_digest: String, audited_base_commit_sha: Option<String>, audit_config_version: u32 }` — immutable binding tying every audit verdict to the exact tree and policy version audited.
- **`HandoffKind`**: `GenerationRotation | MilestoneCheckpoint | Failover`.
- **`DistillerStatus`**: `Succeeded | Degraded { reason: String } | Skipped`.
- **`SwarmBusKind`**: `Assign | Progress | Done | Challenge | Handover | StallAlert | Escalation`.
- **`MergePolicy`**: `KeepBranch` (default) | `FastForwardBase`.
- **`WorkerRunRole` extensions**: Adds `Planner`, `Challenger`, `SpecAuditor`, `AdversarialAuditor`, `HandoffDistiller` alongside existing `Implementer`, `SpecialistReviewer`, `FinalReviewer`, `RaceCandidateA`, `RaceCandidateB`. All five new roles are strictly `read_only = true`.
- **`BlackboardTask` & `WorkerRunRecord` additive fields**:
  - `BlackboardTask`: `orchestration_run_id: Option<String>`, `milestone_id: Option<String>`, `local_task_id: Option<String>`, `criteria: Vec<CompletionCriterion>`.
  - `WorkerRunRecord`: `orchestration_run_id: Option<String>`, `milestone_id: Option<String>`, `generation: Option<u32>`. For run-level/milestone-level Workers without a Kanban task, non-null `task_id` is deterministically set to `<run_id>:<milestone_id>` or `<run_id>:__run__`.
- **`CompletionCriterion`** (tagged enum, deterministically evaluated by Daemon in Layer 1 — zero duplicate shell or protected-path variants):
  - `RatchetPass { ratchet_id: String }` — references a pre-trusted or human-approved **Ratchet** ID. Human callers supplying inline shell verification commands on `OrchestrationStart` register them automatically as run-scoped `RatchetSpec` entries referenced by `RatchetPass { ratchet_id }`, preserving 100% of user ergonomics through a single trusted Ratchet execution pipeline.
  - `FileExists { path: String }` — relative path exists inside the active **Worktree** (canonicalized at access time; rejects symlinks escaping Worktree).
  - `FileMatchesRegex { path: String, pattern: String, must_match: bool }` — bounded regex check over a symlink-contained relative file.
  - `JsonPathEquals { path: String, pointer: String, expected: serde_json::Value }` — RFC 6901 JSON Pointer equality check over a symlink-contained relative file.
  - `BlackboardKeyPresent { key: String, min_version: Option<u64> }` — verifies a confirmed **Blackboard** entry exists in `project:<project_id>`.
  - `CleanGitStatus` — zero unexpected untracked/uncommitted files outside expected checkpoint state.
  - `MaxDiffLines { max_lines: u32 }` — caps total added+removed lines relative to the unit's `audit_base_commit_sha`.
- **`ProposedRatchet`**: `{ id, run_id, milestone_id, proposed_by_run_id, ratchet: RatchetSpec, rationale, status: PendingApproval | Approved | Rejected, inbox_item_id, resolved_by, resolved_at }`.
- **`BudgetTopUp`**: `{ extra_rounds: Option<u32>, extra_generations: Option<u32>, extra_audit_attempts: Option<u32>, extra_wall_clock_secs: Option<u64>, extra_tokens: Option<u64> }`.

---

### 3. Strategy 1: Boost (Multi-Round Adversarial Convergence)

**Boost** drives a single hard, localized objective through iterative adversarial refinement until verified convergence or deterministic budget/plateau halt.

```mermaid
stateDiagram-v2
    [*] --> Exploring: "explore_candidates in 2..=3"
    [*] --> Generating: "explore_candidates == 1"
    Exploring --> Challenging: "All candidates run L1; comparative Challenger picks winner"
    Generating --> VerifyingL1: "Author finishes initial draft"
    VerifyingL1 --> Challenging: "L1 pass (100%)"
    VerifyingL1 --> Improving: "L1 fail AND round < max_rounds AND !plateau"
    VerifyingL1 --> StoppedByLimit: "L1 fail AND (round >= max_rounds OR plateau OR budget)"
    Challenging --> Completed: "0 active BLOCKERs (on L1-green tree)"
    Challenging --> Improving: ">=1 active BLOCKER AND round < max_rounds AND !plateau"
    Challenging --> StoppedByLimit: ">=1 active BLOCKER AND (round >= max_rounds OR plateau OR budget)"
    Improving --> Verifying: "Author addresses BLOCKERs or L1 failures"
    Verifying --> Challenging: "L1 pass AND !plateau AND within budget"
    Verifying --> Improving: "L1 fail AND round < max_rounds AND !plateau"
    Verifying --> StoppedByLimit: "plateau_limit reached OR round >= max_rounds OR budget hit"
    StoppedByLimit --> Improving: "Human Resume on preserved best branch with steering/top-up"
```

#### Behavioral Contract

1. **Optional Exploration Fan-Out (`explore_candidates`)**:
   - Defaults to `1`; allowed range `1..=3` (`400 invalid_explore_candidates` outside `1..=3`).
   - When `explore_candidates > 1`: requires a Git **Project** with a resolvable `HEAD` (`400 explore_requires_git_repo_with_head` otherwise). Spawns `K` isolated **Worktrees** (`swarmoo/orch/<run_id>-cand-1..K`, or `<milestone_branch>-cand-1..K` when nested) executing in parallel (preferring diverse engines via `EngineRouter`, falling back to same engine with distinct exploration angles on single-engine hosts), runs Layer 1 (`DeterministicRatchet`) on each candidate, then dispatches a single clean-context read-only `Challenger` **Worker** (`AuditLayer::Challenge`) with `extra_read_dirs` pointing to all `K` candidate **Worktrees** plus their Layer 1 verdicts.
   - Challenger declares `winner_candidate` plus any `BLOCKER`/`NIT` findings on the winner. Daemon promotes the winner onto the target branch (`swarmoo/orch/<run_id>` for standalone Boost, or temporary milestone integration branch `swarmoo/orch/<run_id>-ms-<milestone_id>` when nested inside Teamwork), records `best_verified_commit_sha` if Layer 1 passed, and immediately tears down losing candidate **Worktrees**.
   - If the winning candidate had a failing Layer 1, Boost immediately enters `Improving` (or `StoppedByLimit` if `max_rounds == 1`); if the winning candidate passed Layer 1 with `0` active `BLOCKER`s, it converges to `Completed`.
2. **Adversarial Convergence Cycle & Fast-Fail L1**:
   - **Generating / Improving**: Author **Worker** (`role = Implementer`, read-write) executes inside its isolated Worktree holding the run/milestone's **Scope Lease**. Rework rounds (`Improving`) resume `cli_session_id` on the same engine (or perform a `Failover` **Hot Handoff** if the engine switched).
   - **VerifyingL1 / Verifying (Fast-Fail)**: Daemon executes full Layer 1 (`DeterministicRatchet`: per-unit baseline `write_allowlist`, `.swarmoo/**`, `protected_paths`, symlink containment, Anti-Tamper Guard, frozen **Ratchets**, objective **Completion Criteria**). **If Layer 1 fails**, Boost **never spends LLM tokens on `Challenger`** — it records the Layer 1 verdict (`diff_digest` updated for plateau tracking) and transitions directly to `Improving` (if `round < max_rounds` and `!plateau` and within budget) or `StoppedByLimit`.
   - **Challenging (L1-Green Trees Only)**: Spawns a fresh clean-context (`resume_session_id = None`), read-only, non-author `Challenger` **Worker** (`challenger` **Prompt**, preferring heterogeneous engine) that submits structured findings via `orchestration_audit_submit` (or CLI `swarmoo orchestrate audit`) using `layer = AuditLayer::Challenge`. Every `BLOCKER` requires non-empty `file`, `line >= 1`, and `rationale` (`400 invalid_blocker_finding`); rejecting with `0` `BLOCKER`s fails with `400 invalid_rejection_without_blocker`; `NIT` never blocks convergence.
   - **Verdict Scoping (Zero Collision with Teamwork Audits)**: Boost verdicts are keyed in `audit_verdicts` with `milestone_scope = "__boost__"` (standalone Boost) or `"<milestone_id>:boost"` (nested Boost inside a Teamwork Milestone), `audit_attempt = current_round`, `layer = DeterministicRatchet | Challenge`. Outer Teamwork Milestone audits use `milestone_scope = "<milestone_id>"`, preventing any primary-key collision.
   - **Explicit Transition Precedence**:
     1. Current tree matches `AuditSnapshotRef` AND Layer 1 passes 100% AND active Challenger `BLOCKER` count == `0` -> `Completed`.
     2. `consecutive_plateau_rounds >= plateau_limit` (default `2`, configurable `>= 1`) -> `StoppedByLimit(PlateauDetected)`.
     3. `current_round >= max_rounds` (default `4`) OR token/wall-clock budget hit -> `StoppedByLimit(MaxRoundsReached | TokenBudgetExceeded | WallClockBudgetExceeded)`.
     4. Otherwise (`L1 failed OR active_blockers > 0`) -> increment `current_round` and enter `Improving`.
3. **Plateau Detection (`diff_digest`) & Best-Verified Branch Preservation**:
   - After each `VerifyingL1` / `Verifying` pass, Daemon computes `diff_digest`: canonical SHA-256 over the sorted `(path, content_sha256, status)` delta against `audit_base_commit_sha` (covering modified, added, deleted, renamed, and untracked files, or non-Git `FileSnapshot` delta).
   - Whenever a round passes `100%` Layer 1 with fewer active `BLOCKER`s than the previous best (breaking ties in favor of the newer round), Daemon commits a checkpoint on the target Boost branch and updates `best_verified_commit_sha`.
   - Upon `StoppedByLimit`, Daemon checks out / preserves `best_verified_commit_sha` (or latest safe Worktree state if no round passed Layer 1 yet), never destroys the branch, posts a User **Inbox** `Blocker` card with remaining `BLOCKER`s and best verified SHA, and supports `Resume` with steering + `BudgetTopUp`.

---

### 4. Strategy 2: Swarm (Parallel Task DAG, Disjoint Leases, Swarm Bus & Stall Monitor)

**Swarm** coordinates multiple parallel **Workers** across a verified task DAG integrating into a dedicated integration branch (`swarmoo/orch/<run_id>` for standalone Swarm, or `swarmoo/orch/<run_id>-ms-<milestone_id>` when nested inside a Teamwork Milestone).

#### Behavioral Contract

1. **Cycle-Checked Task DAG & Scoped IDs**:
   - Every task node (`local_task_id`, `title`, `description`, `deps`, `scope`, `write_allowlist`, `lane`, `ratchets`, `criteria`) is validated on creation via 3-color DFS (`400 invalid_dag_cycle` on cycle, `400 unknown_dependency` on dangling dep).
   - Persisted `blackboard_tasks.id` (and `scope_leases.task_id`) are deterministically namespaced as `<run_id>:<local_task_id>` (with `orchestration_run_id = run_id` and `criteria_json` persisted authoritatively), preventing cross-run ID collisions while keeping `local_task_id` concise for prompts and UI.
   - Nodes with unmet `deps` stay `Blocked`; when all upstream `deps` reach `Done`, Daemon cascades `Blocked -> Pending` and notifies `Scheduler`.
2. **Disjoint `ScopeLease` Ownership, Non-Git Serialization & Integration Worktree**:
   - Every **Swarm** task declares a relative, traversal-free `write_allowlist` (`400 invalid_write_allowlist` on absolute paths, `..`, or `.swarmoo/**`). When a non-empty `write_allowlist` is provided and `scope` is omitted or `"repo-root"`, Daemon defaults `scope` to `swarm:<run_id>:<local_task_id>` so `ScopeLeaseTable` evaluates real path-overlap conflicts rather than falsely serializing disjoint allowlists on `"repo-root"`.
   - **Git Projects**: Each Swarm run owns one persistent integration Worktree (`worktrees/<project_id>/orch-<run_id>`, or `orch-<run_id>-ms-<milestone_id>` when nested). Disjoint tasks execute concurrently in ephemeral child Worktrees forked from the integration branch tip (`audit_base_commit_sha` pinned at fork). Upon passing Layer 1 (and any task **Risk Lane** review), Daemon merges the task branch into the **integration Worktree** (never `primary_repo`) and releases its **Scope Lease**. On `409 merge_conflict`, Daemon re-queues a conflict-resolution rework attempt on the task's Worktree or escalates to User **Inbox** after repair cap.
   - **Non-Git Projects**: Because filesystem snapshots are project-wide and cannot reliably attribute simultaneous modifications by two OS processes across directories, write-capable tasks in a non-Git Project serialize cleanly per Project via a project-wide write lease, guaranteeing accurate `write_allowlist` and Anti-Tamper attribution.
3. **Bounded Fair-Share Worker Pool (Zero Starvation)**:
   - Effective parallelism for a **Swarm** run is `min(config.scheduler.max_concurrent_workers, swarm_config.max_parallel_workers)` (default `swarm_config.max_parallel_workers = 4`).
   - Global dispatch iterates Projects/Runs in deterministic round-robin order (`last_dispatched_project_id`), guaranteeing that an active multi-task **Swarm** in Project A never starves `Pending` tasks or runs in Project B.
4. **Dedicated `Swarm Bus` (Separated from Project `Chat`)**:
   - Scoped strictly to `run_id` in dedicated SQLite tables (`swarm_bus_messages`, `swarm_bus_acks`); never written to `chat_messages`.
   - Each message carries monotonic per-run `seq: u64` (assigned atomically in the SQLite writer savepoint), `channel: String` (default `"general"`), `sender_id: String` (authenticated `worker_run_id`, `"daemon"`, or `"human"`), `kind: SwarmBusKind` (`Assign | Progress | Done | Challenge | Handover | StallAlert | Escalation`), secret-redacted `content: String`, `mentions: Vec<String>` (wakeup doorbells, never CCs), `reply_to_seq: Option<u64>` (atomically records implicit `ack` for `(run_id, reply_to_seq, sender_id)` in the same savepoint), `requires_ack: bool` (defaults `true` for `Assign`, `Challenge`, `Handover`, and directed `@mention` queries), and `acked_by: Vec<SwarmBusAck>`.
   - Emits `IpcEvent::SwarmBusMessageAdded`.
5. **100% Deterministic Daemon Stall Monitor (Race-Free)**:
   - Evaluated on the `3s` maintenance tick using `core.now_utc_ts()` (`ProbeEnv::now_utc()`) — zero LLM tokens spent on monitoring.
   - Live active task states are `InProgress | Ratcheting | Reviewing | Rework | RaceJudging`. Terminal failure states are `TaskStatus::Escalated` (including cancelled tasks carrying `pow_status = "cancelled"`).
   - Detects three deterministic stall conditions:
     1. **`UnansweredMention`**: A message with `requires_ack = true` mentioning an active non-`Done`/non-`Blocked` task/Worker has neither an explicit `ack` nor a `reply_to_seq` reply after `mention_timeout_secs` (default `180s`). Mentions targeting `Done` or `Blocked` tasks are deferred/ignored until active.
     2. **`IdleWithUnfinishedTasks`**: An active task Worker (`InProgress` / `Rework` / `Reviewing`) has emitted zero stream events and zero bus posts for `worker_idle_timeout_secs` (default `300s`). **Explicit exclusions**: tasks legitimately waiting on global Worker pool saturation, `ScopeLease` contention, `PendingRatchetApproval`, `Paused(QuotaExhausted)`, or normal dispatch queue are NEVER classified as idle!
     3. **`DeadEndDag`**: Zero live tasks (`Pending | InProgress | Ratcheting | Reviewing | Rework | RaceJudging`) remain while `>= 1` tasks remain `Blocked` on an upstream dependency in `TaskStatus::Escalated` (including `pow_status = "cancelled"`), making DAG completion unreachable.
   - **Race-Free Nudge & Escalation**:
     - Fingerprinted by `(run_id, stall_kind, target_id, trigger_ref)` in `swarm_stall_records`.
     - For `UnansweredMention`: Daemon posts a deduplicated `StallAlert` on the **Swarm Bus** (up to `max_stall_nudges = 2`, cooldown `120s`). Because headless Workers spawn with `stdin = Stdio::null()`, if the target Worker is currently mid-turn, Daemon queues a session-resumed follow-up turn to execute **only after** the live turn exits (never spawning a second concurrent writer in the same Worktree!).
     - For `IdleWithUnfinishedTasks`: Daemon posts a `StallAlert`, preempts `handle.next_event()` via `tokio::select!`, awaits `WorkerHandle::cancel()` process-group reap confirmation (confirming OS exit), and only then dispatches a replacement/resumed turn (up to `max_stall_nudges = 2`).
     - Upon exceeding `max_stall_nudges`, or **immediately** on `DeadEndDag`, Daemon posts an `Escalation` message on the **Swarm Bus**, creates a User **Inbox** `Blocker` item with exact diagnostics, and transitions the affected task/run to `Escalated`.

---

### 5. Strategy 3: Teamwork & Strategy 4: Goal Alias

**Teamwork** is the unified long-horizon autonomous development engine. **Goal** is a direct entry-point alias normalized into **Teamwork** (see [ADR-0005](adr/0005-unified-teamwork-engine-goal-alias-and-external-artifacts.md)).

To keep `current_generation`, Git checkpoints, and **Generation Handoffs** strictly deterministic and linear, **Teamwork executes at most one active Milestone at a time**, selecting the next unblocked `Pending` Milestone in deterministic `(seq_order, id)` topological order. Intra-milestone parallelism is achieved cleanly via `execution_mode = Swarm`.

```mermaid
stateDiagram-v2
    [*] --> Running: "Static Milestone DAG OR Goal default (auto_decompose=false)"
    [*] --> Planning: "Empty milestones OR Goal with auto_decompose=true"
    Planning --> AwaitingPlanApproval: "Plan valid AND require_plan_approval=true"
    Planning --> Running: "Plan valid AND require_plan_approval=false"
    AwaitingPlanApproval --> Running: "Human approves plan"
    AwaitingPlanApproval --> Planning: "Human rejects with feedback"
    Running --> Auditing: "Active Milestone execution finished"
    Running --> Rotating: "Token / Turn / WallClock / Manual / NoProgress trigger"
    Auditing --> Running: "Audit failed AND audit_attempts < max_audit_attempts"
    Auditing --> Escalated: "audit_attempts >= max_audit_attempts"
    Auditing --> Rotating: "All required audit layers pass AND remaining milestones > 0"
    Auditing --> Completed: "All required audit layers pass AND final milestone -> checkpoint + terminal handoff + landing"
    Rotating --> Running: "Handoff validated & next generation ready"
    Planning --> Paused: "Pause / QuotaExhausted (saves paused_from_status)"
    Running --> Paused: "Pause / QuotaExhausted / PendingRatchetApproval (saves paused_from_status)"
    Auditing --> Paused: "Pause / QuotaExhausted (saves paused_from_status)"
    Rotating --> Paused: "Pause / QuotaExhausted (saves paused_from_status)"
    Paused --> Planning: "Resume / Quota Auto-Wake (restores paused_from_status)"
    Paused --> Running: "Resume / Quota Auto-Wake (restores paused_from_status)"
    Paused --> Auditing: "Resume / Quota Auto-Wake (restores paused_from_status)"
    Paused --> Rotating: "Resume / Quota Auto-Wake (restores paused_from_status)"
    Escalated --> Running: "Human Resume with steering/top-up OR Finding Drop passes completion gate"
    StoppedByLimit --> Running: "Human Resume with budget top-up"
    Running --> Cancelled: "Human Cancel"
    Paused --> Cancelled: "Human Cancel"
    Escalated --> Cancelled: "Human Cancel"
```

#### Teamwork Planning, Replanning & Composition Rules

1. **Three Planning Modes**:
   - **Static DAG Direct Start**: Non-empty `milestones` list validated for DAG acyclicity (`400 invalid_dag_cycle` / `400 unknown_dependency`), composition depth `<= 1`, and allowlist validity; transitions straight to `Running`.
   - **Automatic Planner Phase**: Empty `milestones: []` enters `Planning` and dispatches a clean-context read-only `Planner` **Worker** (`planner` **Prompt** v2, `ModelSlot::Planner`). Planner submits the proposed Milestone DAG via `orchestration_propose_plan` (or CLI `swarmoo orchestrate propose-plan` for headless `Agy`). Daemon deterministically validates the DAG; if `require_plan_approval == false` (default), it auto-applies immediately; if `require_plan_approval == true`, it enters `AwaitingPlanApproval` with a User **Inbox** `Approval` item.
   - **Controlled Dynamic Replanning (`ReplanProposal`)**:
     - **Caller Gate**: Accepted ONLY from `CallerPrincipal::Human` OR the active `WorkerRunRole::Planner` run assigned to this `run_id` (`403 forbidden_worker_action` for Implementers or other Workers).
     - **Immutability & In-Flight Protection**: `Completed` Milestones are strictly immutable (`409 immutable_completed_milestone`). In-flight `Running` or `Auditing` Milestones cannot be mutated or deleted mid-execution (`409 invalid_state_transition`) — only `Pending`, `Blocked`, `BlockedByAudit`, or `Escalated` Milestones may be revised, split, or appended.
     - **Monotonic Security Floors**: A Planner `ReplanProposal` can tighten protections or add criteria, but can NEVER weaken run-level `protected_paths`, change `allow_test_modification` from `false` to `true`, delete human-declared `CompletionCriteria`, or reduce `required_audit_layers` below the run's configured floor (`403 forbidden_security_downgrade`).
     - Any applied replan increments `audit_config_version` (invalidating any stale uncompleted audit attempts).
2. **Planner Ratchet Trust Boundary (ADR-0002 & ADR-0006)**:
   - Planner / `ReplanProposal` may directly attach any non-shell `CompletionCriterion` (`FileExists`, `FileMatchesRegex`, `JsonPathEquals`, `BlackboardKeyPresent`, `CleanGitStatus`, `MaxDiffLines`) and may reference **pre-trusted** `Ratchet` IDs already declared in the Project's `.swarmoo/ratchets.yaml`, active `Scenario`, or Human-authored Run spec.
   - Any **newly proposed shell command** from Planner is **never** auto-executed: Daemon stores it as a `ProposedRatchet` (`status = PendingApproval`), creates a User **Inbox** `Approval` card displaying exact command, args, `working_subdir`, timeout, and rationale, and activates it ONLY after an authenticated `CallerPrincipal::Human` approves it (via `OrchestrationApproveRatchet` OR User `InboxResolve`, both executing one atomic SQLite savepoint handler). If the active Milestone depends on an unresolved `ProposedRatchet`, the run pauses cleanly in `Paused(PendingRatchetApproval)` until resolved (plain `Resume` returns `409 pending_ratchet_approval`).
3. **Max 1-Level Milestone Execution Composition & Branch Isolation**:
   - Each **Milestone** selects `execution_mode`:
     - `SingleWorker`: One headless Implementer **Worker** running in an ephemeral milestone Worktree forked from the persistent `swarmoo/orch/<run_id>` integration Worktree, holding the Milestone's **Scope Lease**.
     - `Boost`: Runs **Boost** inside a temporary milestone integration Worktree (`swarmoo/orch/<run_id>-ms-<milestone_id>`) holding the Milestone's **Scope Lease**. Winning exploration candidates and Boost checkpoints land ONLY on `swarmoo/orch/<run_id>-ms-<milestone_id>`.
     - `Swarm`: Runs **Swarm** (parallel task DAG + **Swarm Bus** + Stall Monitor) integrating subtask branches into the temporary milestone integration Worktree `swarmoo/orch/<run_id>-ms-<milestone_id>`. **Crucial lease rule**: A `Swarm`-mode Milestone holds **NO** parent coarse **Scope Lease**; its child Swarm tasks acquire disjoint fine-grained **Scope Leases** directly in `ScopeLeaseTable`.
   - **Audit-Before-Merge Guarantee**: Regardless of `execution_mode`, NOTHING merges into `swarmoo/orch/<run_id>` until the parent Milestone passes ALL required **Independent Audit** layers against the milestone Worktree!
   - **Hard Depth Cap (`<= 1`)**: Nested composition beyond 1 level is rejected upfront (`400 invalid_composition_depth`).
4. **Milestone Checkpoint Commit & Idempotent Crash Marker**:
   - Only after the single completion gate confirms ALL required **Independent Audit** layers passed on the current `AuditSnapshotRef` does Daemon merge the audited milestone Worktree into the persistent `orch-<run_id>` integration Worktree, create a deterministic Git checkpoint commit containing the trailer:
     `Swarmoo-Checkpoint: run=<run_id> milestone=<milestone_id> attempt=<N> digest=<diff_digest>`
     persist `checkpoint_commit_sha` and `MilestoneStatus::Completed` in SQLite (savepoint-atomic), tear down temporary milestone worktrees, and unlock dependent Milestones.
   - If the **final** Milestone completes, Daemon writes a terminal `MilestoneCheckpoint` handoff (without allocating a new `Context Generation` or checking `max_generations`) and proceeds directly to Branch Landing -> `Completed`. Otherwise it rotates to `generation + 1`.

#### Goal Direct Alias Normalization Rules

When a caller submits `strategy: "goal"` (via `swarmoo goal ...`, `POST /api/v1/goals`, or `POST /api/v1/orchestrations`):
1. **Normalization**: Rewritten immediately at the entry interface to `strategy = OrchestrationStrategy::Teamwork` with `entry_alias = Some("goal")` (used strictly for UI pills, filtering, and telemetry).
2. **Mandatory Objective Criteria**: Must include at least one objective `CompletionCriterion`; empty criteria fail immediately with `400 goal_requires_completion_criterion`. Human-supplied inline shell commands on start are registered as run-scoped trusted `RatchetSpec`s referenced via `RatchetPass { ratchet_id }`.
3. **Single Synthesized Milestone Default**: `auto_decompose: bool` defaults to `false`, creating a single Milestone (`id = "ms-goal-1"`, scoped by `PRIMARY KEY (run_id, id)` so concurrent/repeated Goals never collide) carrying the run's objective, constraints, allowlist, and all `CompletionCriteria` (skipping `Planning`). Passing `auto_decompose: true` runs the normal **Teamwork** `Planning` phase.
4. **Default Audit Layers (100% Aligned with ADR-0005)**:
   - If the criteria set contains at least one `RatchetPass` criterion, default `required_audit_layers = [DeterministicRatchet, SpecConformance]` (`L1 + L2`).
   - Otherwise, default `required_audit_layers = [DeterministicRatchet, SpecConformance, AdversarialAudit]` (`L1 + L2 + L3`).
   - Callers may explicitly override L2/L3; Layer 1 (`DeterministicRatchet`) is always mandatory.

---

### 6. Teamwork Pillar 1: Context Generation Rotation & External Artifact Mirroring

Every **Teamwork** run progresses through monotonically numbered **Context Generations** (`generation = 1, 2, ...`) bounded by `max_generations` (default `20`, top-up-able via `Resume`).

#### Six Deterministic Rotation Triggers

Evaluated deterministically by `RotationEvaluator` (pure in-process module in `swarmoo-memory`):

| # | Trigger Variant | Default Threshold | Evaluation Rule |
| :--- | :--- | :--- | :--- |
| 1 | `TokenRatioThreshold` | `0.70` (`70%` of `context_budget_tokens`) | `(gen.input_tokens + gen.output_tokens) / context_budget_tokens >= threshold` (distinct from resident **Bot** PTY `0.60` default). |
| 2 | `TurnLimit` | `20` turns per generation | `gen.turns_executed >= max_turns_per_generation`. |
| 3 | `WallClockWindow` | `3600s` (60 min) per generation | `core.now_utc_ts() - gen.started_at >= max_generation_wall_clock_secs`. |
| 4 | `MilestoneComplete` | On non-final Milestone completion | Mandatory rotation boundary after Milestone audit approval & Git checkpoint commit when remaining milestones `> 0`. (Final Milestone writes a terminal handoff and completes without burning an extra generation.) |
| 5 | `ManualRotate` | On demand (`/rotate`) | Triggered explicitly by `CallerPrincipal::Human` via CLI, GUI, Debug API, or IPC. |
| 6 | `NoProgressStall` | `3` consecutive turns | Consecutive turns/attempts within the **same** Context Generation produce identical `diff_digest` AND zero newly completed tasks or newly passing criteria. Rotating refreshes context via a clean **Generation Handoff** before escalating. |

#### Authoritative SQLite + External Readable Mirror Layout

SQLite WAL v3 is the **single authoritative source of truth**. Human-readable mirrors are rendered deterministically from structured SQLite JSON rows (zero duplicate `rendered_md` blob stored in SQLite) and written atomically (`write temp + rename`) **outside** the Git **Worktree** ([ADR-0005](adr/0005-unified-teamwork-engine-goal-alias-and-external-artifacts.md)):

```text
~/.swarmoo/projects/<project_id>/orchestrations/<run_id>/
├── plan.md                                  # Rendered from orchestration_milestones
├── generations/
│   └── gen-0001/
│       ├── handoff.md                       # Rendered deterministically from handoff JSON
│       └── handoff.json                     # Canonical structured payload + truth_sha256
├── failovers/
│   └── failover-<handoff_id>.md             # Isolated Hot-Handoff / Steering snapshots (never colliding with gen-NNNN)
└── audits/
    └── ms-<milestone_id>-attempt-<N>.md     # Rendered from audit_verdicts
```

Zero orchestration files are ever written inside the repository working tree or `<repo>/.swarmoo/`. Deleted or truncated mirrors regenerate deterministically from SQLite on read or boot reconcile.

---

### 7. Teamwork Pillar 2: Dual-Layer Generation Handoff & Hot Memory Integration

Every **Generation Handoff** separates immutable Daemon facts from bounded LLM lessons ([ADR-0006](adr/0006-dual-layer-handoff-and-clean-room-multi-layer-audit.md)).

#### Dual-Layer Structure

1. **Layer A — `DeterministicTruthLayer` (Immutable, 100% Daemon-Synthesized)**:
   - Synthesized solely from SQLite + Git + Ratchet ledger (never generated or edited by an LLM):
     - `format_version: u32`, `run_id`, `generation_from`, `generation_to`, `handoff_kind` (`GenerationRotation | MilestoneCheckpoint | Failover`)
     - `immutable_goal: String` (verbatim original objective; validated on entry via `contains_unredacted_secret` -> `400 secret_detected_in_input` if secret present)
     - `hard_constraints: Vec<String>` (verbatim constraints + human steering constraints added on `Resume`; validated on entry via `contains_unredacted_secret`; guaranteed non-empty—defaults to `["Preserve all declared write_allowlist, protected_paths, and passing Ratchets"]` if user supplied none)
     - `completed_milestone_ids: BTreeSet<String>` & `completed_task_ids: BTreeSet<String>`
     - `remaining_milestone_ids: BTreeSet<String>` & `remaining_task_ids: BTreeSet<String>`
     - `branch: Option<String>`, `base_commit_sha: Option<String>`, `head_commit_sha: Option<String>` (`None` for non-Git projects), `checkpoint_commits: Vec<{ milestone_id, commit_sha }>`
     - `git_diff_stat: String`, `diff_digest: String`
     - `ratchet_ledger: Vec<RatchetLedgerEntry>` (latest Daemon-verified L1 & criterion results)
     - `audit_ledger: Vec<AuditSummaryRef>` (latest L1/L2/L3 verdicts and open blockers)
     - `truth_sha256: String` (canonical sorted-key JSON SHA-256 hex digest over all fields above)
2. **Layer B — `DistilledContextLayer` (Bounded, Read-Only, Gracefully Degradable)**:
   - Produced by a clean-context (`resume_session_id = None`), strictly read-only `HandoffDistiller` **Worker** (`handoff_distiller` **Prompt**, `ModelSlot::AutomationSummarizer`) bounded by `distiller_timeout_secs` (default `60s`, enforced preemptively via `tokio::select!`) and `distiller_max_tokens` (default `600` tokens).
   - Strictly four structured fields: `key_decisions: Vec<String>`, `dead_ends: Vec<String>`, `open_risks: Vec<String>`, `recommended_next_action: Option<String>`.
   - **Pre-Persistence Redaction & Token Bounding**: Worker stdout/stderr is scrubbed via `swarmoo_core::redact_secrets` (with lowercase 40-char/64-char hex SHA exemption) before any disk log or persistence, Layer B prose is additionally scrubbed of personal host home paths, and total Layer B tokens are clamped to `distiller_max_tokens` via `swarmoo_memory::truncate_to_tokens`.
   - **Graceful Degradation**: If the Distiller **Worker** fails, times out, hits rate limits, or emits invalid JSON, Daemon marks `distiller_status = Degraded { reason }`, leaves Layer B empty, and commits the pure Deterministic Truth handoff immediately without blocking rotation.

#### Strict Generation-Entry Validation Fence

`validate_handoff_for_resume(handoff, live_db_state)` executes strictly at **atomic generation-entry transitions** (entering `generation_to`, boot recovery of `Rotating`, and cross-engine `Failover` / constraint-adding `Resume` snapshot entry) — NOT before subsequent intra-generation Worker dispatches (which read live SQLite progress once inside the generation):
1. Verify `handoff.run_id == live_db.run_id` and `handoff.generation_to == expected_generation`.
2. Recompute canonical `truth_sha256` from Layer A and assert exact equality (`handoff_hash_mismatch`).
3. Assert **complete partition** against live SQLite authoritative state:
   - `handoff.completed_milestone_ids == db.completed_milestone_ids` AND `handoff.completed_task_ids == db.completed_task_ids` (`handoff_completed_set_mismatch`),
   - `completed_milestone_ids ∩ remaining_milestone_ids == ∅` AND `completed_task_ids ∩ remaining_task_ids == ∅` (`handoff_overlap_violation`),
   - `completed_milestone_ids ∪ remaining_milestone_ids == db.all_non_cancelled_milestone_ids` AND `completed_task_ids ∪ remaining_task_ids == db.all_non_cancelled_task_ids` (`handoff_partition_incomplete`).
4. Assert non-empty `immutable_goal` matching `db.objective`, and every persisted run constraint present in `hard_constraints` (`handoff_constraints_missing`).
5. Assert `contains_unredacted_secret` is `false` across all Layer B fields and free-text fields (excluding structured SHA/commit fields, whose 40/64-char hex digests are also exempted in `redact_secrets`).

If validation fails, Daemon refuses to dispatch the invalid handoff (`409 handoff_validation_failed` on manual resume, or re-synthesizes Layer A from SQLite on automated boot recovery).

#### Bounded Hot Memory Projection vs Full SQLite Layer A (`swarmoo-memory`)

Full Layer A (`DeterministicTruthLayer`) is persisted completely in SQLite for SHA-256 verification and full queryability via `orchestration_handoff_get` / CLI `swarmoo orchestrate handoff`. To guarantee Hot Memory stays strictly within budget without ever silently truncating core invariants or starving `on_demand` Skills:
1. **Priority 0 — Bounded Generation Handoff Projection** (protected floor before Skills):
   - Always includes verbatim `immutable_goal`, all `hard_constraints`, active Milestone pointer + counts (`completed/total`), `head_commit_sha`, `handoff_id` query reference, and bounded Distilled Context (`recommended_next_action`, `key_decisions`, `dead_ends`, `open_risks`).
   - Historical completed ID lists and ratchet/audit ledgers are projected up to the Priority-0 sub-budget; overflow is summarized by count + explicit pointer (`call orchestration_handoff_get(run_id, generation)`).
   - **Hard Invariant**: If `immutable_goal + hard_constraints` alone exceed the mandatory Priority-0 floor (leaving zero room for Role Prompt and protected `on_demand` Skill / Blackboard floors), Daemon rejects on `OrchestrationStart` / `Resume` with `400 constraints_exceed_hot_budget` and **NEVER** falls back to dispatching a handoff-less bare role prompt!
2. **Priority 1–5**: Existing stripped Role Prompt, Assignment & Project Constraints, `Always` Skills (truncated cleanly), protected `on_demand` 1-line Skill Index (`250`-token floor), and Blackboard Pointers (`100`-token floor).
3. Non-orchestration **Bot** sessions and standard single tasks (`generation_handoff = None`) keep the existing `2,500`-token default byte-for-byte unchanged; orchestration runs default to `hot_memory_budget = 3,200` (configurable up to `4,000`).

---

### 8. Teamwork Pillar 3: Independent Multi-Layer Audit & Provenance Enforcement

Every **Milestone** must pass its configured **Independent Audit** layers against the **unmerged milestone Worktree** before checkpointing into `swarmoo/orch/<run_id>`.

#### Audit Layers & Roles

| Layer (`AuditLayer`) | Executor & Role | Mandatory? | Core Checks |
| :--- | :--- | :--- | :--- |
| **`DeterministicRatchet` (L1)** | **Daemon-exclusive** (`RatchetExecutor` + `AntiTamperGuard` + `CriterionEvaluator`) | **Always ON** (cannot be disabled) | Per-unit baseline `write_allowlist`, `.swarmoo/**` lock, `protected_paths` lock, canonical symlink containment, pre-existing test Anti-Tamper Guard, fail-closed skill script SHA-256 gate, frozen & approved **Ratchets**, objective `CompletionCriteria`. **Fast-fails before spending LLM tokens on L2/L3/Challenge.** |
| **`SpecConformance` (L2)** | Clean-context (`resume_session_id = None`), read-only, non-author **Worker** (`WorkerRunRole::SpecAuditor`, `spec_auditor` **Prompt**, `ModelSlot::Reviewer`) | Default ON (configurable per Milestone) | Verifies every spec requirement, acceptance criterion, interface contract, edge case, and Layer 1 PoW evidence against the actual unmerged diff. |
| **`AdversarialAudit` (L3)** | **Separate** clean-context (`resume_session_id = None`), read-only, non-author **Worker** (`WorkerRunRole::AdversarialAuditor`, `adversarial_auditor` **Prompt**, `ModelSlot::Reviewer`) | Default ON for **Teamwork**; for **Goal** alias OFF by default ONLY when `RatchetPass` present, ON otherwise (configurable) | Actively falsifies the deliverable: security/injection/path traversal, concurrency/crash/rollback bugs, tautological or weakened tests (explicitly inspecting any `test_modification_flag` diff), and unverified claims. |
| **`Challenge`** | Clean-context (`resume_session_id = None`), read-only, non-author **Worker** (`WorkerRunRole::Challenger`, `challenger` **Prompt**, `ModelSlot::Reviewer`) | Boost strategy rounds & Exploration judging | Adversarial challenge on L1-green **Boost** trees; picks `winner_candidate` during `Exploring`. |

#### Layer 1 Per-Unit Baseline, Symlink Containment & Anti-Tamper Guard

- **Per-Unit Audit Baseline (`audit_base_commit_sha`)**: Each execution unit records its own fork SHA at start (run base for standalone Boost; current `swarmoo/orch/<run_id>` tip for a Teamwork Milestone; milestone integration tip for a Swarm subtask). Layer 1 computes changed files strictly relative to that unit's `audit_base_commit_sha` (never comparing Milestone 2 against `primary_repo` main `HEAD`).
- **Complete Change Enumeration & Symlink Containment**: Changed-file inspection covers added, modified, deleted, **both old and new paths of renames**, and untracked files. Every file-based `CompletionCriterion`, `working_subdir`, and path check canonicalizes paths inside the active Worktree at access time and fails Layer 1 immediately on any symlink escaping the Worktree. On non-Git projects, `FileSnapshot` tracks `.swarmoo/**` in full (never excluding `.swarmoo/bundles/**` from tamper detection).
- **`protected_paths` & `.swarmoo/**` Locks**: Unconditional Layer 1 failure on any diff touching `.swarmoo/**` or run/milestone `protected_paths`.
- **Default Pre-Existing Test Anti-Tamper Guard**: Inspects unified diff hunks in test files (`tests/**`, `**/*_test.*`, `**/*.test.*`, `**/*.spec.*`, and Rust `#[cfg(test)]` blocks):
  - Fails Layer 1 if pre-existing test functions/cases are deleted, emptied, commented out, or annotated with skip/ignore markers (`#[ignore]`, `.skip(`, `xit(`, `xdescribe(`, `@pytest.mark.skip`, `t.Skip(`).
  - **Explicit Opt-Out (`allow_test_modification: true`)**: Permits legitimate test refactors past Layer 1 while automatically attaching a structured `test_modification_flag` (listing modified test files and altered/removed symbols) into Layer 3's (`AdversarialAudit`) audit brief (elevating Layer 3 to required on that Milestone unless explicitly forced off by human override, in which case the flag attaches to Layer 2).

#### Immutable Audit Snapshot Binding (Zero TOCTOU)

Every audit attempt binds an immutable `AuditSnapshotRef`: `{ audited_diff_digest, audited_base_commit_sha, audit_config_version }` persisted on `audit_verdicts`. Before resuming unfinished audit layers on boot reconcile, accepting a verdict submission, evaluating finding adjudication, or executing the Milestone checkpoint commit, Daemon recomputes the current tree's `diff_digest` and verifies equality with the attempt's `AuditSnapshotRef`. Any drift (tree edit, replan, added constraint, ratchet approval) invalidates all prior verdicts in that attempt and restarts cleanly from Layer 1.

#### Daemon-Authenticated Provenance & Human Control Fence (`403 untrusted_audit_origin`)

Daemon authenticates every request's **`CallerPrincipal`** across IPC, MCP, CLI, and Local Web Debug API:
- **Per-Worker Capability Token (`SWARMOO_WORKER_TOKEN`)**: When spawning any headless `WorkerRun`, Daemon mints a 256-bit random hex capability token held strictly in Daemon RAM (never persisted to SQLite, JSONL logs, or handoffs), mapped authoritatively to `{ worker_run_id, role, read_only, orchestration_run_id, milestone_scope, audit_attempt, expected_audit_layer }`, and injects it into the Worker's process environment (`SWARMOO_WORKER_TOKEN`, forwarded to Codex stdio MCP servers by env-var name via `-c mcp_servers.swarmoo.env_vars=["SWARMOO_WORKER_TOKEN"]` so the secret never appears in `args` or config files). The token travels on the **`IpcFrame::Request` envelope** (`worker_token: Option<String>`, auto-attached by `IpcClient` / `McpContext` on **every** CLI and MCP request whenever `SWARMOO_WORKER_TOKEN` is set) and via optional `X-Swarmoo-Worker-Token` header on Local Web Debug API routes & `POST /api/v1/ipc`. Requests without a worker token arriving over the owner-only local IPC socket (or Debug API with valid Bearer token when enabled) carry `CallerPrincipal::Human`; any request carrying a worker token resolves strictly to `CallerPrincipal::Worker(token_binding)` (or fails with `403 untrusted_audit_origin` / `403 forbidden_worker_action` if unknown/revoked).
- **Audit Submission Gate (`OrchestrationAuditSubmit`)**:
  1. Reject `layer == DeterministicRatchet` unconditionally with `403 untrusted_audit_origin` (Layer 1 is strictly Daemon-internal).
  2. Require `CallerPrincipal::Worker(token_binding)` — a `Human` principal or unauthenticated/mismatched token fails with `403 untrusted_audit_origin` (preventing any caller from spoofing another active auditor's `run_id` over REST or `/api/v1/ipc`).
  3. Verify `token_binding` matches the exact `(run_id, milestone_scope, audit_attempt, layer)`, `worker_run.read_only == true`, and `worker_run.role` matches `layer` (`SpecAuditor` -> L2, `AdversarialAuditor` -> L3, `Challenger` -> `Challenge`).
  4. **Immediate `cli_session_id` Persistence & Isolation Proof**: `spawn_worker_run` persists `cli_session_id` to SQLite immediately upon `WorkerStreamEvent::SessionStarted` (before yielding). On submission, Daemon verifies `worker_run.id` is distinct from all author `worker_run.id`s, `resume_session_id` was `None`, and (when present) `cli_session_id` differs from all author AND prior-layer `cli_session_id`s; for engines that do not emit a session ID prior to tool execution, Daemon enforces clean-profile isolation proof (`resume_session_id == None` + fresh per-run `profile_dir` minted by Daemon) or disqualifies engines unable to isolate sessions.
  5. Every non-approving verdict (`approved == false`) MUST include `>= 1` valid `BLOCKER` (`file`, `line >= 1`, `rationale`) — otherwise `400 invalid_rejection_without_blocker` / `400 invalid_blocker_finding`.
- **Human-Only Control Fence**: `OrchestrationStart`, `OrchestrationPause`, `OrchestrationResume`, `OrchestrationCancel`, `OrchestrationRotate`, `OrchestrationApprovePlan`, `OrchestrationApproveRatchet`, `OrchestrationAdjudicateFinding`, and `InboxResolve(InboxScope::User)` strictly require `CallerPrincipal::Human` (`403 forbidden_worker_action` / `403 untrusted_ratchet_origin` for any `Worker` principal).
- **Engine Diversity**: `EngineRouter` prefers an engine distinct from the Milestone author for Layer 2 and a third distinct engine for Layer 3 (emitting a non-fatal `fallback_warning` on 1- or 2-engine hosts while preserving strict clean-context session isolation).

#### Single Completion Gate & Finding Adjudication

- A Milestone enters `BlockedByAudit` whenever ANY required layer fails or has `>= 1` active `BLOCKER`.
- `OrchestrationAdjudicateFinding` (`Accept` / `Drop`, `CallerPrincipal::Human` only) ONLY updates the target finding's adjudication status and invokes the single authoritative `evaluate_milestone_completion` gate — **never** writing `Completed` directly.
- `evaluate_milestone_completion` promotes a Milestone to checkpoint + `Completed` **ONLY** when:
  1. Current tree still matches the attempt's `AuditSnapshotRef` (`diff_digest`, `base_commit_sha`, `audit_config_version`),
  2. Layer 1 passed 100% on that snapshot,
  3. EVERY layer in `required_audit_layers` has a recorded verdict on that snapshot whose effective status passes (`approved == true`, OR every `BLOCKER` in that verdict has `adjudication == Drop`), AND
  4. Total active (un-dropped) `BLOCKER`s across all required layers equals `0`.
- On failed audit cycles where `audit_attempts < max_audit_attempts` (default `3`), Daemon transitions the Milestone back to `Running` with all structured `BLOCKER` findings attached; when `audit_attempts >= max_audit_attempts`, the Milestone transitions to `Escalated`, preserves the unmerged Worktree and audit evidence, and posts a User **Inbox** `Blocker` item.

---

### 9. Resilience, Failover, Boot Crash Reconcile, Pause/Resume & Branch Landing

#### `Hot Handoff` vs `Generation Handoff` (Quota & Rate-Limit Resilience)

- **Strictly Separate Lifecycles**:
  - `Generation Handoff` rotates **Context Generations** (`generation += 1`, consumes `max_generations`).
  - `Hot Handoff` handles transient provider rate limits (`WorkerStreamEvent::RateLimited`) or quota reserve exhaustion (`swarmoo_quota::needs_handoff`) **within the current Context Generation**: it does **NOT** increment `current_generation`, and does **NOT** consume `max_generations`, `max_rounds`, or `audit_attempts`.
- **Failover Behavior**:
  - Daemon invokes `swarmoo_quota::select_handoff` over configured backup accounts/engines.
  - **Same-engine alternate account**: Re-spawns on the same **Worktree** branch with backup account `config_dir` env overrides.
  - **Cross-engine switch**: Synthesizes an isolated `HandoffKind::Failover` snapshot (keyed by unique `handoff_id`, mirrored under `failovers/failover-<handoff_id>.md`, excluded from rotation recovery queries) containing Deterministic Truth + current uncommitted Worktree `git diff --stat` and compiles its bounded projection into the backup engine's **Hot Memory**.
  - **All Engines Exhausted (`NoHealthyTarget`)**: Transitions run to `Paused(QuotaExhausted { resume_after_epoch_secs })`, persisting `paused_from_status` and `paused_cursor_json`. Zero rounds, generations, or audit attempts are burned. On maintenance ticks once `core.now_utc_ts() >= resume_after_epoch_secs`, at least one candidate is healthy, AND the run is still `Paused(QuotaExhausted)`, Daemon automatically resumes into `paused_from_status`; `CallerPrincipal::Human` may also call `Resume` manually.

#### Fine-Grained Boot Crash Reconcile

During `DaemonCore::init`, `store.reconcile_crashed_runs_and_leases` skips rows owned by non-terminal `orchestration_runs`, and `OrchestrationEngine::reconcile_on_boot` runs **before** `scheduler.hydrate_leases` so `ScopeLeaseTable` hydrates the reconciled lease set cleanly:

| Interrupted Phase | Deterministic Recovery Action | Budget Impact |
| :--- | :--- | :--- |
| `Planning` | Mark crashed Planner `WorkerRun` as `Failed(daemon_restarted)` and re-queue `Planning` cleanly on next Scheduler notify. | Zero penalty |
| `Running` (incl. Boost `Generating`/`Improving`, Swarm live tasks) | **Preserve dirty Worktree intact** (never `git reset --hard`); compute fresh uncommitted `git diff --stat` + `diff_digest`; retain/verify `ScopeLease`; dispatch resumed/fresh **Worker** with recovery diff summary. | Zero penalty |
| `Rotating` | Check SQLite for committed rotation row (`handoff_kind != 'failover'`, `generation_to == current_generation + 1`): if present and passes `validate_handoff_for_resume`, **roll forward** (`current_generation = generation_to`, regenerate missing mirror, invoke shared `check_run_completion` -> `Completed` if no milestones remain else `Running`); otherwise **roll back** cleanly to `generation_from` and re-run rotation. | Zero double-increment |
| `Auditing` | First check the integration branch HEAD for a matching `Swarmoo-Checkpoint` Git trailer (if found, reconcile SQLite milestone completion forward without creating a duplicate commit). Otherwise recompute current milestone `diff_digest` and compare against the attempt's `AuditSnapshotRef`: if unchanged, preserve persisted verdicts (e.g., L1+L2) and dispatch **ONLY** unfinished required audit layers (e.g., L3); if tree or `audit_config_version` drifted, invalidate stale verdicts and restart at L1. | Does **NOT** burn `audit_attempts` |
| `Paused` / `AwaitingPlanApproval` / `StoppedByLimit` / `Escalated` | Hydrate state, `paused_from_status`, `paused_cursor_json`, and retained `ScopeLease`s as-is; keep pending User **Inbox** items intact; re-arm `QuotaExhausted` auto-wake timer if applicable. | Unchanged |

#### `Pause` & `Resume` with Phase Preservation, Steering & Budget Top-Up

- **`Pause`** (`CallerPrincipal::Human`): Persists `paused_from_status` and `paused_cursor_json`, preempts all active **Worker** event loops via `tokio::select!`, awaits `WorkerHandle::cancel()` process-group exit confirmation (`SIGTERM -> 500ms -> SIGKILL`), preserves every **Worktree** and uncommitted file, retains unmerged Worktree `ScopeLease`s, and persists `Paused(UserRequested)`.
- **`Resume`** (`CallerPrincipal::Human`): Accepted from `Paused`, `Escalated`, and `StoppedByLimit` (`409 invalid_state_transition` otherwise; `409 pending_ratchet_approval` if `pause_reason == PendingRatchetApproval` has unresolved blocking `ProposedRatchet`s). Restores the exact `paused_from_status` + `paused_cursor_json` (or `Improving`/`Running` from `StoppedByLimit`/`Escalated`). Accepts optional:
  - `steering_note` (entry-validated via `contains_unredacted_secret`),
  - `add_constraints` (entry-validated, appended permanently to `hard_constraints`, increments `audit_config_version`, mints a new validated `Failover`/steering snapshot),
  - `budget_top_up` (`extra_rounds`, `extra_generations`, `extra_audit_attempts`, `extra_wall_clock_secs`, `extra_tokens`),
  - `retry_milestone_id`.

#### Branch Landing Policy

All Git-backed **Orchestration Runs** execute on isolated branch `swarmoo/orch/<run_id>` (via persistent integration Worktree `worktrees/<project_id>/orch-<run_id>`, never mutating the user's checked-out base working tree during execution):
- **`keep_branch` (Default)**: Keeps `swarmoo/orch/<run_id>` intact, tears down ephemeral worktrees while preserving the branch ref, releases leases, and posts a User **Inbox** `Deliverable` card with branch name, commit range, diff stat, audit verdict summary, and external artifacts directory path.
- **`fast_forward_base` (Opt-in, Git-only)**: Upon completion, checks (a) base repository `git status --porcelain` is completely clean, and (b) `git merge-base --is-ancestor <base_head> <orch_head>` holds. If both succeed, fast-forwards the base branch cleanly and records `landed_commit_sha`. If the base repository is dirty OR diverged, **automatically falls back to `keep_branch`** without failing the run, recording `landing_status = FallbackKeepBranch { reason }` in both SQLite and the `Deliverable` card.

---

### 10. Full-Stack Contracts & Synchronization Surfaces

#### 10.1 SQLite Schema v3 Migration & Savepoint Transactions (`swarmoo-store`)

- **Chained Idempotent Migration**: `SCHEMA_VERSION = 3`. On `SwarmooStore::open`:
  - Fresh empty DB executes v3 `INIT_SQL` directly (`PRAGMA user_version = 3`).
  - Legacy DB with `user_version = 0` (existing tables) or `user_version = 1` runs `migrate_v1_to_v2` followed immediately by `migrate_v2_to_v3`.
  - Existing v2 DB runs `migrate_v2_to_v3`.
  - Existing v3 DB opens idempotently with zero schema mutation.
- **Per-Op `SAVEPOINT` Rollback in `GroupCommitWriter`**: Each queued `GroupCommitWriter::write` job executes inside `tx.savepoint()`. If the job closure returns `Err`, ONLY that savepoint rolls back while preserving healthy sibling jobs in the WAL batch — guaranteeing strict atomicity for compound orchestration mutations (verdict + milestone status, approval + Inbox resolution, handoff + generation transition, bus message + implicit ack).
- **Additive Columns on Existing Tables** (synchronized across SQLite DDL, `TASK_COLS`/`RUN_COLS`, codecs, and domain structs):
  - `blackboard_tasks`: `orchestration_run_id TEXT`, `milestone_id TEXT`, `local_task_id TEXT`, `criteria_json TEXT NOT NULL DEFAULT '[]'`
  - `worker_runs`: `orchestration_run_id TEXT`, `milestone_id TEXT`, `generation INTEGER`
- **New v3 Tables** (trimmed decision-rich schema shapes; note `PRIMARY KEY (run_id, id)` on milestones, `AuditSnapshotRef` columns on `audit_verdicts`, `paused_from_status`/`paused_cursor_json`/`audit_config_version` on `orchestration_runs`, and NO duplicate `rendered_md` blob):

```sql
CREATE TABLE IF NOT EXISTS orchestration_runs (
    id TEXT PRIMARY KEY,
    project_id TEXT NOT NULL,
    strategy TEXT NOT NULL,              -- 'boost' | 'swarm' | 'teamwork'
    entry_alias TEXT,                    -- NULL | 'goal'
    objective TEXT NOT NULL,
    constraints_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL,                -- OrchestrationRunStatus
    paused_from_status TEXT,             -- Exact phase restored on Resume / Quota auto-wake
    paused_cursor_json TEXT,             -- Active milestone_id / boost sub-phase / audit attempt
    pause_reason_json TEXT,
    stop_reason TEXT,
    audit_config_version INTEGER NOT NULL DEFAULT 1,
    config_json TEXT NOT NULL,           -- strategy params, budgets, protected_paths, merge_policy
    branch TEXT,                         -- 'swarmoo/orch/<run_id>' (NULL for non-Git)
    base_commit_sha TEXT,
    best_verified_commit_sha TEXT,
    landing_status_json TEXT,
    current_round INTEGER NOT NULL DEFAULT 0,
    current_generation INTEGER NOT NULL DEFAULT 1,
    consecutive_plateau_rounds INTEGER NOT NULL DEFAULT 0,
    last_diff_digest TEXT,
    total_input_tokens INTEGER NOT NULL DEFAULT 0,
    total_output_tokens INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL,
    finished_at INTEGER
);
CREATE INDEX IF NOT EXISTS idx_orch_runs_project_status
    ON orchestration_runs(project_id, status, updated_at DESC);

CREATE TABLE IF NOT EXISTS orchestration_milestones (
    run_id TEXT NOT NULL,
    id TEXT NOT NULL,
    seq_order INTEGER NOT NULL,
    title TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    deps_json TEXT NOT NULL DEFAULT '[]',
    execution_mode TEXT NOT NULL DEFAULT 'single_worker',
    scope TEXT NOT NULL DEFAULT 'repo-root',
    write_allowlist_json TEXT NOT NULL DEFAULT '[]',
    protected_paths_json TEXT NOT NULL DEFAULT '[]',
    allow_test_modification INTEGER NOT NULL DEFAULT 0,
    required_audit_layers_json TEXT NOT NULL,
    criteria_json TEXT NOT NULL DEFAULT '[]',
    ratchet_ids_json TEXT NOT NULL DEFAULT '[]',
    status TEXT NOT NULL,
    audit_attempts INTEGER NOT NULL DEFAULT 0,
    audit_base_commit_sha TEXT,
    checkpoint_commit_sha TEXT,
    worktree_path TEXT,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (run_id, id)
);
CREATE INDEX IF NOT EXISTS idx_orch_milestones_run ON orchestration_milestones(run_id, seq_order);

CREATE TABLE IF NOT EXISTS orchestration_generations (
    run_id TEXT NOT NULL,
    generation INTEGER NOT NULL,
    milestone_id TEXT,
    trigger_reason TEXT NOT NULL,
    turns_executed INTEGER NOT NULL DEFAULT 0,
    no_progress_streak INTEGER NOT NULL DEFAULT 0,
    input_tokens INTEGER NOT NULL DEFAULT 0,
    output_tokens INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER NOT NULL,
    ended_at INTEGER,
    PRIMARY KEY (run_id, generation)
);

CREATE TABLE IF NOT EXISTS generation_handoffs (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    generation_from INTEGER NOT NULL,
    generation_to INTEGER NOT NULL,
    handoff_kind TEXT NOT NULL,          -- 'generation_rotation' | 'milestone_checkpoint' | 'failover'
    format_version INTEGER NOT NULL DEFAULT 1,
    deterministic_truth_json TEXT NOT NULL,
    truth_sha256 TEXT NOT NULL,
    distilled_json TEXT,
    distiller_status TEXT NOT NULL,      -- 'succeeded' | 'degraded:<reason>' | 'skipped'
    created_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX IF NOT EXISTS idx_handoffs_unique_rotation
    ON generation_handoffs(run_id, generation_to)
    WHERE handoff_kind != 'failover';
CREATE INDEX IF NOT EXISTS idx_handoffs_run_gen
    ON generation_handoffs(run_id, generation_to DESC, created_at DESC);

CREATE TABLE IF NOT EXISTS audit_verdicts (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    milestone_scope TEXT NOT NULL,       -- '<milestone_id>' | '<milestone_id>:boost' | '__boost__'
    audit_attempt INTEGER NOT NULL,
    layer TEXT NOT NULL,                 -- 'deterministic_ratchet' | 'spec_conformance' | 'adversarial_audit' | 'challenge'
    audited_diff_digest TEXT NOT NULL,
    audited_base_commit_sha TEXT,
    audit_config_version INTEGER NOT NULL,
    superseded INTEGER NOT NULL DEFAULT 0,
    auditor_run_id TEXT,                 -- NULL only for Daemon-exclusive Layer 1
    auditor_engine TEXT,
    approved INTEGER NOT NULL,
    winner_candidate TEXT,
    summary TEXT NOT NULL,
    findings_json TEXT NOT NULL DEFAULT '[]',
    evidence_json TEXT NOT NULL DEFAULT '{}',
    created_at INTEGER NOT NULL,
    UNIQUE(run_id, milestone_scope, audit_attempt, layer)
);

CREATE TABLE IF NOT EXISTS proposed_ratchets (
    id TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    milestone_id TEXT,
    proposed_by_run_id TEXT NOT NULL,
    ratchet_json TEXT NOT NULL,
    rationale TEXT NOT NULL,
    status TEXT NOT NULL,                -- 'pending_approval' | 'approved' | 'rejected'
    inbox_item_id TEXT,
    resolved_by TEXT,
    resolved_at INTEGER,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_proposed_ratchets_run ON proposed_ratchets(run_id, status);

CREATE TABLE IF NOT EXISTS swarm_bus_messages (
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    channel TEXT NOT NULL DEFAULT 'general',
    sender_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    content TEXT NOT NULL,
    mentions_json TEXT NOT NULL DEFAULT '[]',
    reply_to_seq INTEGER,
    requires_ack INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER NOT NULL,
    PRIMARY KEY (run_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_swarm_bus_channel ON swarm_bus_messages(run_id, channel, seq);

CREATE TABLE IF NOT EXISTS swarm_bus_acks (
    run_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    actor_id TEXT NOT NULL,
    acked_at INTEGER NOT NULL,
    PRIMARY KEY (run_id, seq, actor_id)
);

CREATE TABLE IF NOT EXISTS swarm_stall_records (
    fingerprint TEXT PRIMARY KEY,
    run_id TEXT NOT NULL,
    stall_kind TEXT NOT NULL,
    target_id TEXT NOT NULL,
    trigger_ref TEXT NOT NULL,
    nudge_count INTEGER NOT NULL DEFAULT 0,
    last_nudged_at INTEGER,
    escalated INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_swarm_stalls_run ON swarm_stall_records(run_id, escalated);
```

#### 10.2 `IpcRequest`, `IpcResponse`, `IpcEvent` & Cross-Protocol Error Mapping (`swarmoo-core`)

- **Authenticated Request Envelope (`IpcFrame::Request`)**: Adds `#[serde(default, skip_serializing_if = "Option::is_none")] pub worker_token: Option<String>` on `IpcFrame::Request` (never limited to a subset of variants), automatically populated from `SWARMOO_WORKER_TOKEN` by `IpcClient` on every CLI request and via `IpcClient::request_with_token` from `McpContext` on every MCP request. `DaemonCore::handle_request_with_token(&self, req: IpcRequest, worker_token: Option<&str>) -> IpcResponse` authenticates `CallerPrincipal::Human` vs `CallerPrincipal::Worker` uniformly across all IPC requests (including `InboxResolve` and all human-only controls).
- **`IpcRequest` additions** (16 cohesive variants + additive `WorkerRunList` filter):
  - `OrchestrationStart(OrchestrationStartSpec)` *(Human only)*
  - `OrchestrationList { project_id, strategy, status, limit }`
  - `OrchestrationGet { run_id }` *(returns `OrchestrationRunDetail` including milestones, generations, latest handoff, audit verdicts, proposed ratchets, external artifacts path, and associated `worker_runs`)*
  - `OrchestrationPause { run_id, reason }` *(Human only)*
  - `OrchestrationResume { run_id, steering_note, add_constraints, budget_top_up, retry_milestone_id }` *(Human only)*
  - `OrchestrationCancel { run_id }` *(Human only)*
  - `OrchestrationRotate { run_id, reason }` *(Human only)*
  - `OrchestrationProposePlan { run_id, proposal }` *(Human or assigned active `Planner` via envelope token)*
  - `OrchestrationApprovePlan { run_id, approved, note }` *(Human only)*
  - `OrchestrationApproveRatchet { run_id, proposed_ratchet_id, approved, note }` *(Human only)*
  - `OrchestrationAuditSubmit { run_id, milestone_scope, layer, approved, summary, findings, winner_candidate }` *(Assigned read-only non-author Worker via envelope token only)*
  - `OrchestrationAdjudicateFinding { run_id, milestone_scope, audit_attempt, layer, finding_index, adjudication, note }` *(Human only)*
  - `OrchestrationHandoffGet { run_id, generation, handoff_id }`
  - `SwarmBusPost { run_id, channel, kind, content, mentions, reply_to_seq, requires_ack }`
  - `SwarmBusRead { run_id, channel, since_seq, limit, mention_target }`
  - `SwarmBusAck { run_id, seq }`
  - Existing `WorkerRunList`: adds optional `orchestration_run_id: Option<String>` filter.
- **`IpcResponse` additions**: `OrchestrationRun(OrchestrationRunDetail)`, `OrchestrationRuns(Vec<OrchestrationRunSummary>)`, `GenerationHandoff(Option<GenerationHandoff>)`, `AuditVerdict(AuditVerdict)`, `ProposedRatchet(ProposedRatchet)`, `SwarmBusMessage(SwarmBusMessage)`, `SwarmBusMessages(Vec<SwarmBusMessage>)`.
- **`IpcEvent` additions** (streamed over Local IPC and SSE `/api/v1/events/stream`):
  - `OrchestrationUpdated(OrchestrationRunSummary)`
  - `OrchestrationMilestoneUpdated { run_id, milestone }`
  - `OrchestrationGenerationRotated { run_id, generation, reason, handoff_id }`
  - `OrchestrationAuditRecorded { run_id, milestone_scope, layer, attempt, approved }`
  - `SwarmBusMessageAdded(SwarmBusMessage)`
- **`WorkspaceSnapshot`**: Adds `#[serde(default)] pub orchestrations: Vec<OrchestrationRunSummary>`.
- **Cross-Protocol Error Mapping**:
  - **Dedicated REST endpoints** (`/api/v1/orchestrations*`, `/api/v1/goals`): Return HTTP status `400` / `401` / `403` / `404` / `409` with JSON `{ "error": { "code": "<machine_code>", "message": "<details>" } }`.
  - **Generic `POST /api/v1/ipc`**: Returns HTTP `200 OK` carrying raw `IpcResponse::Error { code, message }` (consistent with existing pass-through semantics).
  - **MCP (`swarmoo-mcp`)**: Returns JSON-RPC tool result with `isError: true` and structured text/JSON containing `"code": "<machine_code>"` + `"message"`.
  - **Machine Error Code Catalog**:
    - `400`: `invalid_input`, `invalid_dag_cycle`, `unknown_dependency`, `invalid_write_allowlist`, `invalid_blocker_finding`, `invalid_rejection_without_blocker`, `invalid_composition_depth`, `goal_requires_completion_criterion`, `invalid_explore_candidates`, `explore_requires_git_repo_with_head`, `orchestration_requires_git_repo_with_head`, `constraints_exceed_hot_budget`, `secret_detected_in_input`, `path_traversal`
    - `401`: `unauthorized`
    - `403`: `untrusted_audit_origin`, `untrusted_ratchet_origin`, `forbidden_worker_action`, `forbidden_security_downgrade`
    - `404`: `not_found`
    - `409`: `invalid_state_transition`, `immutable_completed_milestone`, `handoff_validation_failed`, `lease_conflict`, `merge_conflict`, `pending_ratchet_approval`, `managed_by_orchestration`

#### 10.3 Local Web Debug API (`127.0.0.1:7788`, 3-Way Synced per `AGENTS.md` Rule 1)

Every GUI orchestration action maps 1:1 to a loopback-only REST endpoint synced simultaneously in `debug_api`, embedded `docs/api.md` (`GET /api.md`), and `debug_api_contract`:

| Method & Path | Semantics |
| :--- | :--- |
| `GET /api/v1/orchestrations?project_id=&strategy=&status=&limit=` | List **Orchestration Runs** (`strategy=goal` filters by `entry_alias = "goal"`). |
| `POST /api/v1/orchestrations` | Start a `boost`, `swarm`, `teamwork`, or `goal` (normalized alias) run. |
| `POST /api/v1/goals` | Direct alias delegating to `POST /api/v1/orchestrations` with `strategy: "goal"`. |
| `GET /api/v1/orchestrations/:run_id` | Fetch full `OrchestrationRunDetail` (including `worker_runs`, milestones, generations, latest handoff, audit verdicts, proposed ratchets, external artifacts path). |
| `POST /api/v1/orchestrations/:run_id/pause` | Pause active run cleanly, preserving worktrees and `paused_from_status`. |
| `POST /api/v1/orchestrations/:run_id/resume` | Resume from `Paused`, `Escalated`, or `StoppedByLimit` with optional `steering_note`, `add_constraints`, `budget_top_up`. |
| `POST /api/v1/orchestrations/:run_id/cancel` | Cancel run, preempt & reap active worker process groups, release leases. |
| `POST /api/v1/orchestrations/:run_id/rotate` | Trigger manual **Context Generation** rotation (`/rotate`) and handoff synthesis. |
| `POST /api/v1/orchestrations/:run_id/plan` | Submit initial Milestone plan or dynamic `ReplanProposal`. |
| `POST /api/v1/orchestrations/:run_id/plan/approve` | Human approval/rejection of a plan in `AwaitingPlanApproval` (atomic with Inbox). |
| `POST /api/v1/orchestrations/:run_id/ratchets/:proposed_id/approve` | Human approval/rejection of a Planner `ProposedRatchet` (atomic with Inbox). |
| `POST /api/v1/orchestrations/:run_id/milestones/:milestone_scope/audit` | Worker-token-authenticated L2/L3/Challenge submission (`403 untrusted_audit_origin` on L1, missing/invalid token, author, or non-RO origin). |
| `POST /api/v1/orchestrations/:run_id/milestones/:milestone_scope/findings/:attempt/:layer/:idx/adjudicate` | Human `Accept` / `Drop` adjudication (re-runs single completion gate). |
| `GET /api/v1/orchestrations/:run_id/handoffs?generation=<N>&handoff_id=<id>` | Inspect verified Dual-Layer **Generation Handoff** or `Failover` snapshot. |
| `GET /api/v1/orchestrations/:run_id/bus?channel=&since_seq=&limit=&mention=` | Read typed **Swarm Bus** messages for a run. |
| `POST /api/v1/orchestrations/:run_id/bus` | Post a typed **Swarm Bus** message. |
| `POST /api/v1/orchestrations/:run_id/bus/:seq/ack` | Explicitly acknowledge a **Swarm Bus** message `#seq`. |
| `GET /api/v1/workers?project_id=&task_id=&orchestration_run_id=&status=&limit=` | Extended existing route supporting `orchestration_run_id` filter for GUI Worker Runs inspection. |

Security invariants preserved: strictly bound to `127.0.0.1` (never `0.0.0.0`), optional `SWARMOO_DEBUG_API_TOKEN` Bearer auth enforced across all `/api/v1/*` routes, optional `X-Swarmoo-Worker-Token` header extracted and forwarded into `handle_request_with_token` across all REST routes and `POST /api/v1/ipc`, and wildcard CORS disabled unless explicitly opted in.

#### 10.4 CLI (`swarmoo orchestrate` & `swarmoo goal` Entry Alias + Headless AGY Parity)

- **Human & Worker CLI (`swarmoo orchestrate`)** *(every CLI IPC command automatically attaches `SWARMOO_WORKER_TOKEN` from the process environment onto `IpcFrame::Request`, authenticating headless `Agy` Workers on permitted subcommands and enforcing `403 forbidden_worker_action` on `inbox ack` and all human-only controls)*:
  - `swarmoo orchestrate start --project <id> --strategy <boost|swarm|teamwork|goal> --objective <text> [--constraint ...] [--criterion ...] [--ratchet-cmd ...] [--spec-file <path>] [--explore-candidates <1..3>] [--max-rounds <N>] [--plateau-limit <N>] [--max-parallel <N>] [--max-generations <N>] [--auto-decompose] [--require-plan-approval] [--allow-test-modification] [--protected-path <glob>...] [--merge-policy <keep_branch|fast_forward_base>]`
  - `swarmoo orchestrate list [--project <id>] [--strategy <boost|swarm|teamwork|goal>] [--status <st>]`
  - `swarmoo orchestrate show <run_id>`
  - `swarmoo orchestrate pause|resume|cancel|rotate <run_id> ...`
  - `swarmoo orchestrate propose-plan <run_id> --json <payload-or-file>` *(used by headless `Agy` Planner / Human)*
  - `swarmoo orchestrate approve-plan <run_id> --approve|--reject [--note ...]` *(Human only)*
  - `swarmoo orchestrate approve-ratchet <run_id> <proposed_ratchet_id> --approve|--reject [--note ...]` *(Human only)*
  - `swarmoo orchestrate audit <run_id> <milestone_scope> --layer <spec_conformance|adversarial_audit|challenge> --approved <true|false> --summary <text> [--findings-json ...] [--winner <cand>]` *(used by headless `Agy` L2/L3/Challenger)*
  - `swarmoo orchestrate adjudicate <run_id> <milestone_scope> <attempt> <layer> <idx> --accept|--drop [--note ...]` *(Human only)*
  - `swarmoo orchestrate handoff <run_id> [--generation <N>] [--handoff-id <id>]`
  - `swarmoo orchestrate bus post|read|ack <run_id> ...`
- **`swarmoo goal` Entry Alias (YAGNI Lean Surface)**:
  - `swarmoo goal --project <id> --objective <text> --criterion ...` (direct entry alias forwarding straight to `orchestrate start --strategy goal`, requiring `>= 1` criterion). Post-creation inspection and lifecycle control use `swarmoo orchestrate list --strategy goal`, `show`, `pause`, `resume`, `cancel`, `rotate`, `handoff`, and `bus`.
- **Headless `EngineKind::Agy` (`effective_mcp == false`) Alignment**:
  - Update `write_agy_settings` `RO_SUBCOMMANDS` and `headless.rs` AGY `cli_hint` to remove `inbox ack` and add `orchestrate list`, `orchestrate show`, `orchestrate handoff`, `orchestrate propose-plan`, `orchestrate audit`, and `orchestrate bus` (`post`, `read`, `ack`), ensuring 3-engine hosts can route `Agy` cleanly to `Planner`, `Challenger`, `SpecAuditor`, `AdversarialAuditor`, or `Swarm` roles without MCP.

#### 10.5 Eight Cohesive Worker-Safe `swarmoo-mcp` Tools (Extending 17 -> 25 Tools)

`McpContext` stores `bundles_dir: Option<PathBuf>` (sourced from `SwarmooPaths::bundles_dir()`, preserving Windows named-pipe paths) and `worker_token: Option<String>` alongside `SWARMOO_RUN_ID`, attaching `worker_token` to the `IpcFrame::Request` envelope on **every** MCP call (`IpcClient::request_with_token`). Inside `swarmoo-mcp`'s `handle_tool_call`, Daemon-issued Worker contexts (`worker_token.is_some() || run_id.is_some()`) fail-close if `bundle_hash` is missing or invalid, enforce `bundle.policy.allowed_swarmoo_tools` whenever `bundle_hash` is present (closing unfiltered MCP access on Codex/other Tier-1 CLIs), and preserve legacy Track-1 resident PTY `Bot` (`run_id == None && worker_token == None && bundle_hash == None`) behavior unchanged. On Codex headless launches, `SWARMOO_WORKER_TOKEN` is forwarded by env-var name via `-c mcp_servers.swarmoo.env_vars=["SWARMOO_WORKER_TOKEN"]` so the secret never appears in command `args` or config files. Human-only lifecycle controls (`orchestration_start`, `orchestration_control`) are intentionally **excluded** from MCP (served via CLI, GUI, and Local Web Debug API) so autonomous Workers cannot spawn nested runs or mutate their own budgets:

| # | Tool Name | Purpose | Permitted Roles |
| :--- | :--- | :--- | :--- |
| 1 | `orchestration_list` | List **Orchestration Runs** filtered by `project_id`, `strategy`, or `status`. | All Workers (RO & RW) |
| 2 | `orchestration_status` | Fetch full run state: phase, milestones, active generation, budgets, audit verdicts, pending `ProposedRatchet`s, branch landing status. | All Workers (RO & RW) |
| 3 | `orchestration_propose_plan` | Submit initial Milestone plan or dynamic `ReplanProposal` for non-completed, non-in-flight milestones (Daemon enforces immutability, security floors & `ProposedRatchet` gating). | `planner` only |
| 4 | `orchestration_audit_submit` | Submit structured `spec_conformance`, `adversarial_audit`, or `challenge` verdict (`approved`, `findings`, optional `winner_candidate`); authenticated via `SWARMOO_WORKER_TOKEN` (`403 untrusted_audit_origin` on violation). | `spec_auditor`, `adversarial_auditor`, `challenger` only |
| 5 | `orchestration_handoff_get` | Read the full verified Dual-Layer **Generation Handoff** (or `Failover` snapshot) for a run/generation. | All Workers (RO & RW) |
| 6 | `swarm_bus_post` | Post a typed message (`assign`, `progress`, `done`, `challenge`, `handover`, etc.) with `channel`, `mentions`, `reply_to_seq`, and `requires_ack` to the run's **Swarm Bus**. | Swarm participants & auditors |
| 7 | `swarm_bus_read` | Read **Swarm Bus** messages by `channel`, `since_seq`, `mention_target`, and `limit`. | All Workers (RO & RW) |
| 8 | `swarm_bus_ack` | Explicitly acknowledge a **Swarm Bus** message `#seq` to satisfy Stall Monitor tracking. | Swarm participants |

`CLAUDE_RO_ALLOWED_TOOLS` / `CLAUDE_RO_DISALLOWED_TOOLS` are updated in lockstep: `inbox_ack` is removed from Worker RO allowlists, and the role-appropriate subset of the 8 tools above is allowed.

#### 10.6 Versioned Embedded Built-in Prompts (`CapabilityLibrary`)

Four new built-in **Prompts** are embedded into the single self-contained binary alongside one versioned update (`BUILTIN_PROMPT_IDS` grows from 7 to 11; all overridable and versioned `@vN` via `CapabilityLibrary`):

- **`challenger`** (`role: reviewer`, `read_only: true`, `model_slot: reviewer`, `version: 1`): Adversarial **Boost** Challenger and optional multi-candidate explorer judge; evaluates L1-green diff(s) + Layer 1 evidence, picks `winner_candidate` when exploring, reports concrete `file:line` `BLOCKER`s and optional `NIT`s via `orchestration_audit_submit` (`layer = challenge`) or `swarmoo orchestrate audit`.
- **`spec_auditor`** (`role: reviewer`, `read_only: true`, `model_slot: reviewer`, `version: 1`): Clean-context Layer 2 (`SpecConformance`) Auditor; audits spec requirements, acceptance criteria, and interface contracts directly against the diff and Layer 1 PoW without trusting author prose.
- **`adversarial_auditor`** (`role: reviewer`, `read_only: true`, `model_slot: reviewer`, `version: 1`): Separate clean-context Layer 3 (`AdversarialAudit`) Auditor; actively falsifies deliverables across security/path boundaries, concurrency/recovery, silent failure modes, and weakened/tautological tests (explicitly inspecting any `test_modification_flag` diff).
- **`handoff_distiller`** (`role: reviewer`, `read_only: true`, `model_slot: automation_summarizer`, `version: 1`): Bounded read-only Distiller; emits strict JSON (`key_decisions`, `dead_ends`, `open_risks`, `recommended_next_action`) strictly within token budget, never repeating secrets or host paths, never claiming unverified completion.
- **`planner`** (`version: 2`, updated from `version: 1`): Adds **Teamwork** Milestone DAG decomposition, max 1-level `SingleWorker | Boost | Swarm` composition selection, non-shell `CompletionCriterion` / pre-trusted **Ratchet** attachment vs `ProposedRatchet` declaration, and incomplete-only `ReplanProposal` discipline via `orchestration_propose_plan` or `swarmoo orchestrate propose-plan`.
- **Existing Built-in Prompt & Tool-Policy Alignment (`CapabilityLibrary`)**:
  - `worker.md` (`version: 2`): Adds `orchestration_list`, `orchestration_status`, `orchestration_handoff_get`, `swarm_bus_post`, `swarm_bus_read`, and `swarm_bus_ack` to `frontmatter.tools` so `Implementer` Workers in Boost/Swarm/Teamwork are permitted to use Swarm Bus and Handoff MCP tools when `bundle.policy.allowed_swarmoo_tools` is enforced.
  - `admin.md` (`version: 2`): Adds read-only orchestration/bus inspection tools (`orchestration_list`, `orchestration_status`, `orchestration_handoff_get`, `swarm_bus_read`).
  - `reviewer.md` & `final_reviewer.md`: Remove `inbox_ack` from `frontmatter.tools`; `merge.rs` adds `"inbox_ack"` to `MUTATING_SWARMOO_TOOLS` and updates `default_tools_for_role` so `orchestration_propose_plan` and `orchestration_audit_submit` are role-filtered cleanly.
- **Role-Binding Isolation in `CapabilityLibrary::resolve_bundle`**: Specialized orchestration `WorkerRunRole`s (`HandoffDistiller`, `Challenger`, `SpecAuditor`, `AdversarialAuditor`, `Planner`) pin their dedicated built-in/overridden prompt ID and are **NOT** clobbered by generic Global/Project `BindingScope::Role(BotRole::Reviewer)` `prompt_override` bindings unless explicitly overridden on the Run or Milestone spec (protecting `handoff_distiller`'s JSON schema & `AutomationSummarizer` slot and L2/L3/Challenger prompts).

#### 10.7 Desktop GUI (`swarmoo-gui`) & TUI (`swarmoo-tui`)

- **Desktop GUI (`Kanban -> Tasks | Runs | Blackboard`)**:
  - Preserves the fixed 6-tab top navigation (`Projects | Bots | Chat | Kanban | Inbox | Settings`, per ADR-0004).
  - Expands the existing `Kanban` top segmented switch (`Board | Blackboard`) into a 3-way segmented control: **`Tasks | Runs | Blackboard`** (preserving `Tasks = 0` and `Blackboard = 1`, adding `Runs = 2` so `open_blackboard()` and Command Palette shortcuts stay 100% intact).
  - **`Runs` List & Progressive-Disclosure Composer**: Shows active/historical runs with strategy pills (`Boost`, `Swarm`, `Teamwork`, and `Goal` alias badge), status badges, generation/round counters, and progress bars. The "New Run" drawer exposes Objective, Strategy, and Criteria upfront while collapsing budgets, `protected_paths`, `allow_test_modification`, `explore_candidates`, and `merge_policy` under an expandable Advanced section.
  - **Run Detail Drawer** (5 concise sub-tabs):
    1. *Overview & Controls*: Live status (including `paused_from_status` when paused), branch & landing status, `Pause`, `Resume` (inline steering note + constraint + budget top-up fields when `Paused`/`Escalated`/`StoppedByLimit`), `Rotate`, `Cancel`, and external artifacts path.
    2. *Milestones / DAG*: Ordered Milestone cards with execution mode pill, `L1 / L2 / L3` audit layer pass/fail/pending pills, `checkpoint_commit_sha`, and inline `Accept`/`Drop` finding adjudication.
    3. *Handoffs*: Generation/Failover selector displaying Layer A (Deterministic Truth + SHA-256 badge) cleanly separated from Layer B (Distilled Context + `Succeeded`/`Degraded` badge).
    4. *Swarm Bus*: Monotonic `#seq` feed with channel filter, `SwarmBusKind` badges, ack status pills, Stall Alerts, and human post/ack box.
    5. *Worker Runs*: Queries `OrchestrationRunDetail.worker_runs` / `GET /api/v1/workers?orchestration_run_id=<id>` and reuses the existing read-only VT **Worker** Terminal viewer for every **Worker Run** belonging to the orchestration.
  - **User `Inbox` Cards**: Renders structured cards for `plan_approval`, `proposed_ratchet_approval` (showing exact command/args/cwd), `orchestration_escalation`, and `orchestration_deliverable` (showing branch name and any `fast_forward_base -> keep_branch` fallback notice), wired atomically through `InboxResolve`.
- **TUI (`swarmoo-tui`)**:
  - Adds a read-only **Orchestration Runs** tab target alongside resident **Bot** PTYs and **Worker Run** streams (`Alt+Left`/`Alt+Right`), displaying active runs, milestone/generation progress, `L1/L2/L3` audit badges, and live read-only **Swarm Bus** / active **Worker** output tail. Input/paste keys remain strictly ignored in read-only views.

---

## Testing Decisions

### Testing Philosophy (Replace, Don't Layer — Interface as Test Surface)

Following `codebase-design` and `DEEPENING.md`:
- **The interface is the test surface**: Orchestration behavior is verified through `DaemonCore`'s public `IpcRequest` / `IpcEvent` interface, the Local Web Debug API HTTP interface, the `swarmoo-mcp` JSON-RPC stdio interface, and pure in-process policy interfaces—never by inspecting private struct fields or fragile internal helper call counts.
- **Observable behavior only**: Tests assert on persisted SQLite state, emitted `IpcEvent`s, Git commits/branches/worktrees, external mirror files, HTTP status / IPC error codes / MCP `isError + code`, and User **Inbox** items—so internal implementation refactors never break valid behavioral tests.
- **Deterministic adapters, zero flaky sleeps**: All Layer A and Layer B tests run completely offline and deterministically using `ScriptedWorkerBackend`, `ScriptedRatchetRunner`, `StaticCliProbe`, `FixtureProbeEnv` (advancing virtual clock directly via `core.now_utc_ts()`), tempdir SQLite v3 databases, and tempdir Git repos.

### Objective 3-Layer Testing Strategy

#### Layer A — Pure Deterministic Unit & Deep-Module Seam Contract Tests

Tested across pure policy modules (`swarmoo-core`, `swarmoo-store`, `swarmoo-memory`, `swarmoo-capabilities`) and the deepened `DaemonCore` / `OrchestrationEngine` seam:

1. **Schema v3 Migration, Savepoints & Store Integrity** (`swarmoo-store`):
   - Chained idempotent upgrades: legacy `user_version = 0 -> 2 -> 3`, `1 -> 2 -> 3`, `2 -> 3`, fresh DB direct v3, and idempotent v3 open.
   - `GroupCommitWriter` per-op `SAVEPOINT` rollback: an inner failing compound op rolls back completely while healthy sibling ops in the same WAL batch commit cleanly.
   - Two default **Goal** runs coexist cleanly with `PRIMARY KEY (run_id, id)` (`"ms-goal-1"`), Swarm `<run_id>:<local_task_id>` scoping avoids collisions, and `Swarm Bus` `#seq` increments monotonically with atomic `reply_to_seq` implicit ack.
2. **Pure Policy Invariants & Redaction** (`swarmoo-core`, `swarmoo-memory`, `swarmoo-capabilities`, `swarmoo-daemon`):
   - `swarmoo_core::redact_secrets`: strips API/Bearer/env secrets while preserving 40-char lowercase Git SHA-1 and 64-char SHA-256 digests intact; `contains_unredacted_secret` rejects secrets on verbatim entry inputs (`400 secret_detected_in_input`); raw Worker stdout/stderr scrubbed BEFORE JSONL write and `error_summary` persistence.
   - All 6 `RotationEvaluator` triggers (`0.70` token ratio, turn limit, wall-clock delta, milestone complete, manual rotate, same-gen no-progress streak).
   - `HandoffBuilder` + `HandoffValidator`: SHA-256 tamper rejection, completed-ID mismatch, completed/remaining overlap, **incomplete partition (dropped remaining ID)** rejection, missing constraint rejection, bounded Hot Memory projection preserving `on_demand` Skill floor (`400 constraints_exceed_hot_budget` on overflow, zero handoff-less fallback).
   - `resolve_bundle`: generic `BindingScope::Role(BotRole::Reviewer)` `prompt_override` does NOT clobber `handoff_distiller`, `challenger`, `spec_auditor`, `adversarial_auditor`, or `planner`.
   - `AntiTamperGuard` & `CriterionEvaluator`: per-unit `audit_base_commit_sha` (Milestone 2 never falsely rejected for Milestone 1 edits), canonical symlink escape blocked, renames (both ends)/deletes/untracked covered, non-Git `.swarmoo/**` tracked in snapshot, deleted/skipped pre-existing tests blocked by default, `allow_test_modification: true` emits `test_modification_flag` for L3.
3. **Boost End-to-End Seam Contracts**:
   - L1 failure fast-fails directly to `Improving` (or `StoppedByLimit`) with `0` `Challenger` spawns; L1-green trees enter `Challenging` (`AuditLayer::Challenge`); edits during `Improving` must pass `Verifying` AND re-pass `Challenging` before converging.
   - `explore_candidates = 3` parallel isolated Worktrees + L1 checks + comparative Challenger winner promotion + losing worktree teardown; rejection of `0`/`4` and non-Git `explore_candidates > 1`.
   - `diff_digest` plateau (`plateau_limit = 2`) and `max_rounds` preserve `best_verified_commit_sha` on `StoppedByLimit`, followed by `Resume` with `BudgetTopUp` reaching `Completed`.
4. **Swarm End-to-End Seam Contracts**:
   - Cycle rejection (`400 invalid_dag_cycle`), per-task default scope allowing disjoint `write_allowlist` parallel execution, non-Git per-project write serialization, cross-project fair-share scheduling (Project A Swarm never starves Project B).
   - Legacy `Scheduler` ignores `orchestration_run_id IS NOT NULL` tasks and never merges them into `primary_repo`.
   - Dedicated `Swarm Bus` isolation from `Chat`, `reply_to_seq` implicit ack + explicit `swarm_bus_ack`.
   - Deterministic Stall Monitor via `FixtureProbeEnv` clock: `UnansweredMention` queues post-turn nudge (never double-writing live Worktree), `IdleWithUnfinishedTasks` excludes global-cap/lease/quota/approval waits and preempts + awaits `WorkerHandle::cancel()` via `tokio::select!` before re-dispatch, `DeadEndDag` immediately escalates on `TaskStatus::Escalated` (`pow_status = "cancelled"`).
5. **Teamwork & Goal Alias End-to-End Seam Contracts**:
   - Static DAG, auto Planner (`require_plan_approval: false` vs `true`), `ReplanProposal` caller gate (Planner/Human only), `409 immutable_completed_milestone` on `Completed`, `409 invalid_state_transition` on `Running`/`Auditing`, `403 forbidden_security_downgrade` on weakened `protected_paths`/`allow_test_modification`/audit floor.
   - `ProposedRatchet` trust boundary: non-shell criteria & pre-trusted Ratchet IDs auto-attach; new shell commands pause in `Paused(PendingRatchetApproval)` (plain `Resume` -> `409 pending_ratchet_approval`), Worker self-approval via `InboxResolve` or `OrchestrationApproveRatchet` rejected with `403`, atomic Human approval updates Inbox + Ratchet + resumes run.
   - Max 1-level composition: nested `Boost` / `Swarm` integrates ONLY into temporary `swarmoo/orch/<run_id>-ms-<milestone_id>` branch (zero pollution of `swarmoo/orch/<run_id>` if parent L3 fails), `Swarm` child milestone holds zero parent coarse lease, depth `> 1` -> `400 invalid_composition_depth`.
   - `Goal` alias: `400 goal_requires_completion_criterion` when empty; single synthesized `"ms-goal-1"` by default; `L1+L2` when `RatchetPass` present else `L1+L2+L3`; `entry_alias = "goal"` preserved.
   - External mirrors rendered solely under `~/.swarmoo/projects/<project_id>/orchestrations/<run_id>/` (zero `git status` pollution in Worktree); Distiller timeout (preempted via `tokio::select!`) degrades cleanly to pure Layer A; final Milestone completes without burning an extra generation.
6. **Independent Audit Provenance, TOCTOU & Single Completion Gate**:
   - L1 failure skips L2/L3 (`0` LLM audit spawns).
   - Separate clean-context (`resume_session_id == None`), read-only, heterogeneous engine dispatch for L2 and L3; `cli_session_id` persisted immediately on `SessionStarted` BEFORE submission check.
   - `403 untrusted_audit_origin` verified across ALL attack vectors: external L1 submit, spoofed active auditor `run_id` without valid `SWARMOO_WORKER_TOKEN`, Human attempting `audit_submit`, author `run_id`/`cli_session_id` reuse, non-read-only caller, wrong role/layer/attempt.
   - `AuditSnapshotRef` TOCTOU guard: tree edit or constraint addition mid-audit invalidates prior L1/L2 verdicts and forces restart at L1.
   - Finding `Drop` adjudication: dropping L2's last `BLOCKER` does **NOT** mark `Completed` while L3 is missing or failing; only when the single completion gate confirms current-tree L1 + all required layers pass + 0 active blockers does the Milestone checkpoint and complete. `approved == false` with 0 blockers rejected (`400 invalid_rejection_without_blocker`).
7. **Resilience, Failover, Crash Reconcile & Branch Landing**:
   - `RateLimited` -> `Hot Handoff` (isolated `Failover` snapshot on engine switch) with **zero** increment to `current_generation`, `current_round`, or `audit_attempts`; all-engines-limited -> `Paused(QuotaExhausted)` preserving `paused_from_status` and auto-resuming to that exact phase when virtual clock crosses `resume_after_epoch_secs`.
   - `Pause` preempts silent/hung Worker immediately (`tokio::select!`), preserves dirty Worktree + `paused_from_status` (tested across `Planning`, `Running`, `Auditing`, `Rotating`), and `Resume` restores the exact phase.
   - Boot Crash Reconcile (running BEFORE `hydrate_leases`, retaining orchestration leases): `Planning` re-dispatch, `Running` dirty Worktree preserved + diff summary, `Rotating` roll-forward (with shared completion check) vs rollback, `Auditing` reconciling existing `Swarmoo-Checkpoint` trailer OR resuming only unfinished layers when `diff_digest` matches (and restarting L1 when drifted) without burning `audit_attempts`.
   - Branch landing: default `keep_branch` + `Deliverable`; `fast_forward_base` succeeding on clean ancestor base AND automatically falling back to `keep_branch` with recorded reason on dirty or diverged base repo.

#### Layer B — Local Web Debug API, `docs/api.md`, MCP & CLI Contract Tests

1. **Local Web Debug API Contract Suite (`debug_api_contract`)**:
   - End-to-end HTTP integration tests covering all 17 `/api/v1/orchestrations*` + `/api/v1/goals` routes + `GET /api/v1/workers?orchestration_run_id=`, SSE streaming of the 5 new `IpcEvent`s, Bearer auth, `127.0.0.1` binding, REST HTTP error statuses (`400`/`403`/`404`/`409`) vs generic `POST /api/v1/ipc` `200 OK` wrapping `IpcResponse::Error`.
   - **Live `GET /api.md` Route Parity Test**: Parses embedded `docs/api.md` and asserts 1:1 parity with mounted routes (`AGENTS.md` Rule 1).
2. **MCP 8-Tool Stdio Contract Suite (`swarmoo-mcp`)**:
   - JSON-RPC `tools/list` asserts 25 tools (17 existing + 8 new worker-safe tools) with `additionalProperties: false`, confirming `orchestration_start` and `orchestration_control` are NOT exposed over MCP.
   - Verifies `SWARMOO_WORKER_TOKEN` propagation, runtime `bundle.policy.allowed_swarmoo_tools` enforcement (blocking disallowed tools on Codex/RO workers), and MCP `isError: true` + machine `code` mapping (`untrusted_audit_origin`, `forbidden_worker_action`).
3. **CLI & AGY Sandbox Contract Tests (`swarmoo`, `swarmoo-cli-adapter`)**:
   - Argument parsing and end-to-end IPC dispatch for `swarmoo orchestrate ...` (including `propose-plan`, `audit`, `adjudicate`) and `swarmoo goal ...` alias normalization; verifies `write_agy_settings` `RO_SUBCOMMANDS` permits AGY orchestration/bus commands while excluding `inbox ack`.

#### Layer C — `mac-host` Native Build, GUI Visual Verification & Real-CLI Smoke

1. **Native Workspace Verification (`mac-host`)**:
   - Run `cargo-reclaim . --all --yes` before build, then `ulimit -n 4096 && cargo test --workspace --offline --quiet` natively on `mac-host` (`AGENTS.md` Rule 2; zero stale Linux `target/` artifacts).
2. **Desktop GUI & TUI Smoke (`mac-host`)**:
   - Launch native `swarmoo` binary connected to local Daemon, verify `Kanban -> Tasks | Runs | Blackboard` 3-way switch (confirming `Blackboard` remains intact), Run composer, 5-tab Run Detail Drawer, Inbox approval/deliverable cards via Local Web Debug API + visual inspection, and TUI read-only orchestration tab.
3. **Isolated `/tmp` Sandbox Real-CLI Smoke**:
   - Run a small real-CLI **Boost** and **Goal** smoke test against an isolated throwaway Git repository under `/tmp` with a temporary `SWARMOO_HOME`, verifying clean worktree isolation, external artifact creation, Layer 1–3 audit completion, and safe `keep_branch` landing without leaking secrets or touching any workspace repo.

### Prior Art in Codebase

- **`daemon_seam` integration suite** (`crates/swarmoo-daemon`): Drives `DaemonCore` through `IpcRequest` with `ScriptedWorkerBackend`, `ScriptedRatchetRunner`, `StaticCliProbe`, and tempdir Git repos — direct blueprint for Layer A orchestration seam tests.
- **`debug_api_contract` suite** (`crates/swarmoo-daemon`): Spins up the real loopback HTTP server, verifies Bearer auth, status/error codes, SSE frames, and live `GET /api.md` route parity — extended directly for Layer B.
- **`ten_project_collab_suite`** (`crates/swarmoo-daemon`): Exercises multi-project concurrency, leases, and deterministic collaboration end-to-end inside `cargo test --workspace` — informs multi-project Swarm fairness tests.

---

## Out of Scope

1. **Nested composition deeper than 1 level**: Running `Teamwork` inside `Teamwork`, or nesting `Swarm` inside `Boost` inside a Milestone, is explicitly rejected (`400 invalid_composition_depth`).
2. **External orchestration frameworks, runtime scripts, or cloud coordinators**: Swarmoo remains a single self-contained local Rust binary with zero dependency on external workflow engines, remote queues, or third-party orchestration libraries.
3. **Automatic `git push` or Pull Request creation**: Branch landing stops locally at `keep_branch` or `fast_forward_base` on the user's local Git repository; pushing to remotes or opening PRs remains an explicit human action.
4. **Tier-2 PTY-only CLIs as headless Orchestration Workers**: Autonomous Orchestration **Workers** (`Implementer`, `Planner`, `Challenger`, `SpecAuditor`, `AdversarialAuditor`, `HandoffDistiller`) use Track-2 headless structured Tier-1 CLIs (`ClaudeCode`, `Codex`, `Agy`); Track-1 interactive PTY **Bots** remain unaffected for human collaboration.
5. **Distributed multi-host execution or external SaaS databases**: All persistence stays local in SQLite WAL v3 and `~/.swarmoo/`.
6. **Modifying existing `Fast` / `Standard` / `Full` single-task Risk Lane contracts**: Existing single-task Kanban workflows (`orchestration_run_id IS NULL`) remain fully backward-compatible alongside `Orchestration Runs`.

---

## Further Notes

- **Vertical Implementation Plan**: Broken into 13 tracer-bullet vertical-slice tickets across 5 waves (with strictly disjoint crate/file ownership across every parallel wave) in [`docs/ORCHESTRATION-PLAN.md`](ORCHESTRATION-PLAN.md) and `.scratch/orchestration-strategies/issues/01..13-*.md`.
- **Zero Secrets Guarantee**: Every persisted SQLite field, worker `.jsonl` log, `error_summary`, rendered external mirror (`handoff.md`, `audits/*.md`), and `Swarm Bus` message enforces `AGENTS.md` Rule 3 via pre-persistence `swarmoo_core::redact_secrets` and entry secret rejection (`400 secret_detected_in_input`).
