# Swarmoo

Swarmoo is a local orchestration center that coordinates multiple native Coding CLIs working together on software projects.

## Core Entities

**Project**:
A collaborative workspace bound to a Git repository, containing a shared **Chat**, **Blackboard**, **Worktree** set, and its participating **Bots**.
_Avoid_: Workspace (as a synonym for Project), repo container

**Bot**:
A persistent collaborator backed 1:1 by a native Coding CLI running inside a dedicated interactive terminal, identified by a role, nickname, and pixel avatar.
_Avoid_: Agent, worker process, tab

**Human Super-Bot**:
The human user modeled as the highest-priority **Bot** (outranking **Admin Bot** and worker **Bots**), capable of soft-preempting queued instructions or sending an immediate hard interrupt.
_Avoid_: Operator, external user

**Admin Bot**:
The default coordinating **Bot** of a **Project** that breaks down goals, delegates work to worker **Bots**, and manages cross-engine collaboration.
_Avoid_: Master agent, manager service

**Chat**:
A **Project**-scoped live conversation stream shared by the **Human Super-Bot** and **Bots** for discussion, debate, and direct instructions (including per-task channels).
_Avoid_: Thread, room, log

**Inbox**:
A directed action queue for items requiring handling—split between User Inbox (approvals, blockers, decisions, deliverables for the **Human Super-Bot**) and **Bot** Inbox (targeted requests and wakes).
_Avoid_: Notification feed, mailbox

**Blackboard**:
The **Project**'s versioned, persistent source of truth for confirmed specifications, architecture decisions, task states, and review conclusions, updated via compare-and-swap.
_Avoid_: Shared state store, KV cache

**Scheduler**:
The single lifecycle and event orchestrator that prioritizes, deduplicates, retries, and dispatches wakes across all **Bots**, enforcing circuit breakers and **Human Super-Bot** preemption.
_Avoid_: Dispatcher, job runner

## Runtime & Isolation

**Bot Session**:
The live runtime binding of a **Bot** to its interactive terminal, **Worktree**, **Bare Profile**, **Hot Memory**, and delivery/state lifecycle.
_Avoid_: PTY handle, CLI process

**Worktree**:
An isolated Git working tree and branch assigned to a **Bot** or task so parallel **Bots** never clobber each other's uncommitted files.
_Avoid_: Sandbox folder, checkout copy

**Bare Profile**:
An isolated launch environment for a native Coding CLI that preserves user login credentials while stripping extraneous extensions, skills, memories, and native sub-agent spawning.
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

## Collaboration, Memory & Quota

**Proof of Work (PoW)**:
Verifiable evidence (such as changed files within an allowlist and command/test results) attached by a worker **Bot** before a task can enter review or complete.
_Avoid_: Deliverable summary, completion report

**Hot Memory**:
A compact initial context packet assembled from **Project** constraints, active **Blackboard** pointers, and role instructions injected when a **Bot Session** starts or rotates.
_Avoid_: System prompt, memory dump

**Hot Handoff**:
Automatic continuity transfer when a **Bot** hits rate limits or quota reserves: checkpointing work, generating a handoff summary, and resuming on the same **Worktree** branch with a backup account or engine.
_Avoid_: Failover, bot restart

**Sleepytoken**:
An opt-in background routine that uses spare quota shortly before a reset window to discover redacted unfinished ideas and implement them in isolated **Worktree** branches with **Proof of Work**.
_Avoid_: Idle runner, auto-coder
