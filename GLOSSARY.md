# Swarmoo

Swarmoo is a local orchestration center that coordinates multiple native Coding CLIs working together on software projects.

## Core Entities

**Project**:
A collaborative workspace bound to a Git repository or local directory, containing a shared **Chat**, **Blackboard**, **Worktree** set, capability bindings, and participating **Bots** and **Workers**.
_Avoid_: Workspace (as a synonym for Project), repo container

**Bot**:
A persistent collaborator backed 1:1 by a native Coding CLI running inside a dedicated interactive terminal, identified by a **Prompt**, nickname, and pixel avatar, used for ongoing human-directed or peer-to-peer collaboration.
_Avoid_: Agent, worker process, tab

**Worker**:
A task-scoped execution seat backed by a native Coding CLI running as a headless structured subprocess, dispatched by the **Scheduler** to execute a single task or review end-to-end (with session resume for rework) and torn down upon completion.
_Avoid_: Permanent bot, PTY worker, background job

**Admin Bot**:
An optional resident **Bot** using the `admin` **Prompt** for human-delegated planning or cross-slice discussion, without holding mandatory scheduling authority over the **Scheduler**.
_Avoid_: Master agent, mandatory dispatcher

**Human Super-Bot**:
The human user acting with highest priority (outranking all **Bots** and **Workers**), capable of soft-preempting queued instructions or sending an immediate hard interrupt.
_Avoid_: Operator, external user

**Chat**:
A **Project**-scoped live conversation stream shared by the **Human Super-Bot**, **Bots**, and **Workers** for discussion, debate, and direct instructions (including per-task channels).
_Avoid_: Thread, room, log

**Inbox**:
A directed action queue for items requiring handling—split between User Inbox (approvals, blockers, decisions, deliverables for the **Human Super-Bot**) and **Bot** Inbox (targeted requests and wakes).
_Avoid_: Notification feed, mailbox

**Blackboard**:
The **Project**'s versioned, persistent source of truth for confirmed specifications, architecture decisions, task states, and review conclusions, updated via compare-and-swap.
_Avoid_: Shared state store, KV cache

**Scheduler**:
The single deterministic orchestrator that enforces **Risk Lanes**, task dependency DAGs, **Scope Leases**, heterogeneous review limits, **Ratchet** gates, headless **Worker** execution, and event-driven delivery across all **Bots** and **Workers**.
_Avoid_: Dispatcher, job runner, LLM coordinator

## Multi-Agent Orchestration

**Orchestration Run**:
A persistent, multi-step autonomous execution instance governed by a scheduling strategy (**Boost**, **Swarm**, or **Teamwork**) that coordinates multiple **Worker Runs** across rounds, parallel branches, or days.
_Avoid_: Workflow job, pipeline run, single task

**Boost**:
A multi-round adversarial convergence strategy for hard, localized problems that cycles through generation, independent challenge, targeted improvement, and deterministic verification until convergence or budget exhaustion.
_Avoid_: Retry loop, standard review lane

**Swarm**:
A parallel multi-agent execution strategy that decomposes work into a task dependency DAG with exclusive file ownership, a bounded **Worker** pool, a dedicated **Swarm Bus**, and automated stall detection.
_Avoid_: Worker batch, parallel chat

**Teamwork**:
A long-horizon autonomous development strategy combining persistent **Project** state, a **Milestone** dependency graph with controlled replanning, **Context Generation** rotation, **Generation Handoffs**, and **Independent Audits**. **Goal** is a single-objective alias of **Teamwork** driven directly by objective **Completion Criteria**.
_Avoid_: Static pipeline, indefinite single session

**Milestone**:
A scoped, independently auditable stage within a **Teamwork** run whose completion is irreversible and serves as a checkpoint boundary for **Generation Handoffs**.
_Avoid_: Subtask, phase tag

**Context Generation**:
An isolated execution epoch within a long-horizon **Orchestration Run**, bounded by token, turn, wall-clock, or **Milestone** limits, started with a fresh session and **Hot Memory** compiled from the prior **Generation Handoff**.
_Avoid_: Session retry, chat compaction

**Generation Handoff**:
A structured, verified continuity artifact transferring immutable goals, constraints, completed work, verified evidence, and distilled engineering lessons across **Context Generations** or **Milestones**.
_Avoid_: Handoff (unqualified), **Hot Handoff**, chat summary

**Independent Audit**:
A multi-layer verification gate combining daemon-enforced deterministic checks with clean-context, read-only, non-author **Workers** to validate specification conformance and adversarially falsify deliverables before acceptance.
_Avoid_: Self-review, single reviewer pass

**Swarm Bus**:
A typed, **Swarm**-scoped asynchronous message board with monotonic sequence numbers, channels, directed mentions, explicit acknowledgments, and stall tracking, separated from human **Chat**.
_Avoid_: **Chat**, event log, broadcast queue

**Completion Criterion**:
An objective, machine-checkable condition evaluated deterministically by the daemon against the active **Worktree** or **Blackboard** to decide whether a **Milestone** or **Goal** is genuinely complete.
_Avoid_: Self-reported done, prompt checklist

## Scheduling & Quality Gates

**Risk Lane**:
The execution rigor tier of a task—`Fast` (Lane A: direct execution + **Ratchet**), `Standard` (Lane B: execution + single-round heterogeneous review), or `Full` (Lane C: spec-gated execution with optional dual-engine race and single final audit).
_Avoid_: Priority level, pipeline mode

**Scope Lease**:
A deterministic concurrency lock over a logical scope or file-path allowlist that prevents overlapping **Workers** from editing the same files simultaneously, in both Git and non-Git **Projects**.
_Avoid_: File mutex, branch lock

**Ratchet**:
A trusted, human- or project-declared deterministic verification command executed by the **Scheduler** against a task's working tree to turn recurring review findings into permanent automated checks.
_Avoid_: Ad-hoc script, self-reported test

**Proof of Work (PoW)**:
Verifiable evidence—changed files within the declared allowlist, **Ratchet** verdicts, and command/test outputs—required before a task can enter review or complete.
_Avoid_: Deliverable summary, completion report

## Capability Library

**Prompt**:
A versioned role foundation defining identity, stance, working discipline, and enforceable execution constraints (such as read-only policy and default model slot); each **Bot** or **Worker** resolves exactly one active **Prompt** via override inheritance.
_Avoid_: Raw system string, skill

**Skill**:
A versioned, composable capability module (`SKILL.md` with optional `references/` and `scripts/`) encoding reusable domain knowledge or procedures, bound in sets (`always` injected or `on_demand` indexed for progressive retrieval) with layered `add`, `override`, and `disable` rules.
_Avoid_: Plugin, prompt fragment

**Scenario**:
A reusable, named capability bundle combining **Skill** bindings, optional **Prompt** override, default **Risk Lane**, and trusted **Ratchet** checks that can be composed onto **Projects** or individual tasks.
_Avoid_: Project preset, hardcoded template

## Runtime & Isolation

**Bot Session**:
The live runtime binding of a resident **Bot** to its interactive terminal, **Bare Profile**, **Hot Memory**, and event-driven delivery lifecycle.
_Avoid_: PTY handle, CLI process

**Worker Run**:
An isolated headless execution of a **Worker** bound to a specific task snapshot, **Worktree** (or leased path scope), **Bare Profile**, and structured event stream, supporting session resume for rework and clean process-group cancellation.
_Avoid_: Warm pool slot, background shell

**Worktree**:
An isolated Git working tree and branch assigned to a **Worker** or task so parallel **Workers** never clobber each other's uncommitted files.
_Avoid_: Sandbox folder, checkout copy

**Bare Profile**:
An isolated launch environment for a native Coding CLI that preserves user login credentials while stripping unmanaged host extensions, external skills, and native sub-agent spawning, and mounting only Swarmoo's managed **Prompt** and **Skill** library.
_Avoid_: Clean mode, stripped config

**Local IPC Session**:
A multiplexed local connection between a Swarmoo client (`GUI`, `TUI`, `MCP`, or CLI) and the background Daemon carrying typed requests, responses, and live events.
_Avoid_: Socket client, RPC wrapper

**Client Terminal**:
A frontend replica of a **Bot Session**'s terminal state maintained by `GUI` or `TUI` from streamed snapshots and output bytes.
_Avoid_: Terminal widget, pane state

**Remote Access**:
An optional, password-protected web view of live **Bot** terminals and the User **Inbox** exposed via a quick tunnel without SSH.
_Avoid_: Remote server, tunnel gateway

## Memory & Quota

**Hot Memory**:
A priority-budgeted initial context packet compiled from the active **Prompt**, `always` **Skills**, a compact `on_demand` **Skill** index, **Project** constraints, and active **Blackboard** pointers when a **Bot Session** starts or rotates.
_Avoid_: System prompt, memory dump

**Hot Handoff**:
Automatic continuity transfer when a **Bot** or **Worker** hits rate limits or quota reserves: checkpointing work, generating a handoff summary, and resuming on the same **Worktree** branch with a backup account or engine.
_Avoid_: Failover, bot restart

**Sleepytoken**:
An opt-in background routine that uses spare quota shortly before a reset window to discover redacted unfinished ideas and implement them in isolated **Worktree** branches with **Proof of Work**.
_Avoid_: Idle runner, auto-coder
