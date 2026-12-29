# Swarmoo Local Web Debug API (`api.md`)

Swarmoo Daemon exposes a local HTTP/1.1 debugging and automation API on **`http://127.0.0.1:7788`** (strictly loopback-only).

Every GUI action, resident Bot terminal inspection, headless Worker terminal inspection, Scheduler workflow, Capability Library operation, and configuration update can be executed directly over HTTP by `curl`, scripts, or AI agents.

This exact document is embedded in the binary and served live at:

```bash
curl -s http://127.0.0.1:7788/api.md
```

---

## Startup & Security Flags

| Setting | CLI Flag (`swarmoo daemon run`) | Environment Variable | Default |
| :--- | :--- | :--- | :--- |
| Port (`0` disables) | `--debug-api-port <PORT>` | `SWARMOO_DEBUG_API_PORT` | `7788` |
| Allow Browser CORS | `--debug-api-cors` | `SWARMOO_DEBUG_API_CORS=1` | `false` |
| Optional Bearer Token | `--debug-api-token <TOKEN>` | `SWARMOO_DEBUG_API_TOKEN` | unset |

- Bind address is strictly `127.0.0.1` (never `0.0.0.0`).
- Wildcard CORS is disabled by default unless `--debug-api-cors` / `SWARMOO_DEBUG_API_CORS=1` is set.
- When `SWARMOO_DEBUG_API_TOKEN` is set, all `/api/v1/*` routes require `Authorization: Bearer <TOKEN>`.
- Optional `X-Swarmoo-Worker-Token: <HEX_TOKEN>` header is extracted across **all** `/api/v1/*` REST routes and `POST /api/v1/ipc` and forwarded into `DaemonCore::handle_request_with_token`. When omitted, the caller resolves as `Human`; when present, it must match an active RAM-only 256-bit Worker capability token (empty, invalid, or revoked tokens fail closed with `403 untrusted_audit_origin`).
- `GET /api.md` remains readable for self-discovery.

---

## Response Envelope

- **Success**: HTTP `200 OK` with JSON body (`text/markdown` for `/api.md`, `text/plain` for `terminal?format=text|ansi`, `text/event-stream` for `/api/v1/events/stream`).
- **Generic `POST /api/v1/ipc` errors**: HTTP `200 OK` carrying raw `IpcResponse::Error { code, message }` (pass-through semantics).
- **REST Error**: HTTP `4xx`/`5xx` with `{ "error": { "code": "<machine_code>", "message": "<details>" } }`.
  - `400`: `invalid_json`, `invalid_input`, `invalid_dag_cycle`, `unknown_dependency`, `invalid_write_allowlist`, `spec_required_for_full_lane`, `race_requires_git_repo_with_head`, `invalid_blocker_finding`, `invalid_rejection_without_blocker`, `invalid_composition_depth`, `goal_requires_completion_criterion`, `invalid_explore_candidates`, `explore_requires_git_repo_with_head`, `orchestration_requires_git_repo_with_head`, `constraints_exceed_hot_budget`, `secret_detected_in_input`, `invalid_skill_dir`, `path_traversal`, `bad_request`
  - `401`: `unauthorized`
  - `403`: `untrusted_ratchet_origin`, `untrusted_audit_origin`, `forbidden_worker_action`, `forbidden_security_downgrade`
  - `404`: `not_found`
  - `409`: `conflict`, `cas_conflict`, `allowlist_violation`, `merge_conflict`, `session_stopped`, `invalid_state_transition`, `immutable_completed_milestone`, `handoff_validation_failed`, `lease_conflict`, `pending_ratchet_approval`, `managed_by_orchestration`

---

## 1. Health, Snapshot & Self-Discovery

### `GET /api.md`
Returns this API documentation in Markdown.

### `GET /api/v1/health`
Returns daemon liveness, PID, version, and bound Debug API port.

### `GET /api/v1/snapshot`
Returns the full `WorkspaceSnapshot` (`projects`, `bots`, `tasks`, `user_inbox`, `active_runs`, `scope_leases`, `quota`, `ledger`, `remote`, `config`).

---

## 2. Universal IPC Pass-Through & Event Stream

### `POST /api/v1/ipc`
Executes **any** `swarmoo_core::IpcRequest` directly as JSON and returns the exact `IpcResponse` JSON.

```bash
curl -s -X POST http://127.0.0.1:7788/api/v1/ipc \
  -H 'Content-Type: application/json' \
  -d '"Ping"'
```

### `GET /api/v1/events?since=<seq>&limit=<n>`
Cursor-based event polling (daemon keeps the last 512 events in memory). Returns `{ "latest_seq": 42, "events": [{ "seq": 41, "event": ... }] }`.

### `GET /api/v1/events/stream`
Server-Sent Events (`text/event-stream`) streaming live `IpcEvent` JSON frames (`BotStateChanged`, `ChatMessageAdded`, `InboxUpdated`, `TaskUpdated`, `WorkerRunUpdated`, `WorkerSnapshot`, `WorkerOutput`, `SchedulerNotice`, `PtySnapshot`, `PtyOutput`, `WorkspaceChanged`, `OrchestrationUpdated`, `OrchestrationMilestoneUpdated`, `OrchestrationGenerationRotated`, `OrchestrationAuditRecorded`, `SwarmBusMessageAdded`).

---

## 3. Projects & Templates

### `GET /api/v1/projects`
Lists all registered projects.

### `POST /api/v1/projects`
Creates or updates a project **without** auto-spawning an `Admin` bot unless `spawn_admin: true` is explicitly passed.

```json
{
  "id": "proj-demo",
  "name": "Demo",
  "primary_repo_path": "/Users/dfbb/Sites/agents/tmp",
  "jrpg_theme": "office",
  "safety_mode": "tiered",
  "spawn_admin": false
}
```

### `DELETE /api/v1/projects/:project_id`
Deletes a project, its leases/runs/bindings, and resident bots.

### `POST /api/v1/projects/batch`
Creates or updates multiple projects in one call and emits `WorkspaceChanged`. Body: `{ "projects": [<ProjectUpsertInput>, ...] }`. Returns `Project[]`.

### `POST /api/v1/projects/:project_id/template/export`
Body: `{ "dest": "/path/to/template.zip" }`

### `POST /api/v1/templates/import`
Body: `{ "src": "/path/to/template.zip", "repo_path": "/path/to/new/repo" }`

---

## 4. Bots & Resident PTY Terminal Control

### `GET /api/v1/bots?project_id=<id>`
Lists resident Bots (all projects or filtered by `project_id`).

### `POST /api/v1/bots`
Spawns a resident PTY Bot (`role`: `"admin" | "planner" | "worker" | "reviewer"`; `BotRole::Human` is removed).

### `POST /api/v1/bots/:bot_id/restart` | `POST /api/v1/bots/:bot_id/teardown` | `DELETE /api/v1/bots/:bot_id`
Restarts, stops, or deletes a resident Bot.

### `GET /api/v1/bots/:bot_id/terminal?format=json|text|lines|ansi&tail=100`
Inspects the resident Bot's live VT terminal buffer (`swarmoo_vt::Terminal`).

### `POST /api/v1/bots/:bot_id/input`
Body: `{ "text"?: "...", "enter"?: bool, "keys"?: ["Enter"], "raw_base64"?: "..." }`

### `POST /api/v1/bots/:bot_id/resize`
Body: `{ "cols": 120, "rows": 36 }`

### `POST /api/v1/bots/:bot_id/wait`
Waits for `state_in`, `contains_text`, `not_contains_text`, or `chat_after_id` up to `timeout_ms`.

---

## 5. Project Chat

### `GET /api/v1/chat?project_id=<id>&channel_id=main&limit=50`
Lists chat messages in chronological order.

### `POST /api/v1/chat`
Body: `{ "project_id": "...", "channel_id": "main", "sender_id": "human", "content": "..." }` (also accepts `"sender_bot_id"` / `"sender"` as aliases for `"sender_id"`).

Supports local `@all`, `@BotNickname`, and cross-project `@<project>:<bot>` wakeup routing.

---

## 6. Inbox (User & Bot)

### `GET /api/v1/inbox?scope=user|bot&project_id=<id>&bot_id=<id>`
Lists Inbox items (`scope` defaults to `"user"`).

### `POST /api/v1/inbox`
Creates a new Inbox item (`InboxNew` JSON).

### `POST /api/v1/inbox/:item_id/resolve`
Body: `{ "approved": true, "choice": "snake_case", "note": "Approved" }` (`choice` and `note` are optional; when provided, they are merged as `choice: <value>` / `choice: <value> — <note>` and persisted into the resolved item's `payload_json.resolution_note`).

### `POST /api/v1/inbox/:item_id/reopen`
Reopens a resolved reversible Inbox item (`Blocker`, `Deliverable`, or regular `Decision`) back to `pending` (for Undo). Returns `409 conflict` on irreversible `approval` items or `single_engine_race_confirm` decisions.

---

## 7. Kanban Tasks, Risk Lanes, PoW, Structured Review & Ratchets

### `GET /api/v1/tasks?project_id=<id>&status=<st>&lane=<fast|standard|full>&task_id=<id>&limit=<n>`
Lists Kanban tasks (`status` covers `blocked | pending | in_progress | ratcheting | ready_for_review | reviewing | rework | race_judging | done | escalated`).

### `POST /api/v1/tasks`
Creates or updates a v2 `TaskSpec`. Rejects DAG cycles with `400 invalid_dag_cycle`, missing Lane C `spec_key` with `400 spec_required_for_full_lane`, and custom `ratchets` from non-Human/non-Admin `actor_id` callers with `403 untrusted_ratchet_origin`.

```json
{
  "project_id": "proj-demo",
  "title": "Add schema migration",
  "description": "Idempotent v1 -> v2 upgrade",
  "lane": "full",
  "execution_mode": "single",
  "scope": "store",
  "write_allowlist": ["crates/swarmoo-store/**"],
  "scenarios": ["critical-full"],
  "spec_key": "spec/v2",
  "deps": [],
  "ratchets": []
}
```

### `POST /api/v1/tasks/:task_id/cancel`
Cancels any non-`done` task (works on `pending`/`blocked` as well as in-flight tasks), stops active worker runs, releases its **Scope Lease**, marks `status: "escalated"` with `pow_status: "cancelled"`, and suppresses `worker_run_failed` Blocker spam. Returns `404 not_found` if missing and `409 conflict` if already `done`.

### `DELETE /api/v1/tasks/:task_id`
Cancels active worker runs, releases its **Scope Lease**, tears down ephemeral headless task worktrees, deletes the SQLite task row, and emits `WorkspaceChanged`.

### `POST /api/v1/tasks/:task_id/pow`
Submits Proof-of-Work (`PowEvidence`). On Track-2 headless tasks this stores supplemental metadata without bypassing Daemon **Ratchets**; on Track-1 resident Bot tasks it transitions `in_progress -> ratcheting`.

### `POST /api/v1/tasks/:task_id/review`
Submits a structured review report (`ReviewFinding[]`). Every `blocker` requires non-empty `file`, `line >= 1`, and `rationale` (`400 invalid_blocker_finding` otherwise). `nit` findings never block approval.

```json
{
  "summary": "One blocker and one nit",
  "winner_candidate": "a",
  "findings": [
    { "severity": "blocker", "file": "src/lib.rs", "line": 42, "rationale": "unchecked bounds" },
    { "severity": "nit", "rationale": "consider clearer helper name" }
  ]
}
```

### `POST /api/v1/tasks/:task_id/findings/:round/:idx/adjudicate`
Accepts or drops a specific review finding (`Accept` / `Drop`). Dropping the last active `blocker` immediately promotes the task to `done` and releases its **Scope Lease**.

```json
{ "adjudication": "drop", "note": "false positive" }
```

### `POST /api/v1/tasks/:task_id/ratchets/run`
Manually executes frozen pre-run Daemon **Ratchets** and `write_allowlist` checks for a task worktree, returning `RatchetResult[]`.

---

## 8. Headless Worker Runs & Scope Leases

### `GET /api/v1/workers?project_id=<id>&task_id=<id>&orchestration_run_id=<run_id>&status=<st>&limit=<n>`
Lists headless `WorkerRunRecord`s (`cli_session_id`, `bundle_hash`, `input_tokens`, `output_tokens`, `status`, `orchestration_run_id`, `milestone_id`, `generation`).

### `GET /api/v1/workers/:run_id`
Fetches a single `WorkerRunRecord`.

### `GET /api/v1/workers/:run_id/terminal?format=json|text|lines|ansi&tail=100`
Returns the read-only VT terminal projection of a headless **Worker** run's NDJSON stream (falling back to `worker_logs_dir/<run_id>.jsonl` after ring-buffer eviction).

### `POST /api/v1/workers/:run_id/cancel`
Cancels an in-flight headless **Worker** process group (`SIGTERM -> 500ms -> SIGKILL`).

### `GET /api/v1/leases?project_id=<id>`
Lists active `ScopeLeaseRecord`s preventing overlapping concurrent edits.

---

## 9. Unified Capability Library (Prompts, Skills & Scenarios)

Legacy `/api/v1/prompts*` routes have been removed and return **`404 Not Found`**.

### `GET /api/v1/capabilities?kind=prompt|skill|scenario&project_id=<id>&q=<tokens>`
Lists unified capability summaries (`Project > Global > Builtin`) with fast in-memory token filtering, telemetry (`hit_count`, `last_used_at`), and `script_trust`.

```bash
curl -s "http://127.0.0.1:7788/api/v1/capabilities?kind=skill&q=blocker"
```

### `GET /api/v1/capabilities/:kind/:id?project_id=<id>&version=latest|<N>`
Fetches the full `PromptAsset`, `SkillAsset`, or `ScenarioAsset` (with stripped body separate from raw markdown).

### `PUT /api/v1/capabilities/:kind/:id`
Saves a `global` or `project` override, validating YAML frontmatter and minting an append-only `@vN` snapshot.

```bash
curl -s -X PUT http://127.0.0.1:7788/api/v1/capabilities/prompt/worker \
  -H 'Content-Type: application/json' \
  -d '{"layer":"global","content":"---\nrole: worker\nmodel_slot: coder\n---\n# Worker\n","note":"lean tweak"}'
```

### `DELETE /api/v1/capabilities/:kind/:id?layer=global|project&project_id=<id>`
Deletes the live override file while preserving `.versions/` history.

### `GET /api/v1/capabilities/:kind/:id/versions?layer=global|project&project_id=<id>`
Lists append-only `CapabilityVersionRecord` snapshots.

### `POST /api/v1/capabilities/:kind/:id/rollback`
Body: `{ "layer": "global", "project_id": null, "target_version": 1 }` — appends a new snapshot `@v(N+1)` restoring `@vK`.

### `POST /api/v1/capabilities/skills/import`
Body: `{ "src_dir": "/path/to/skill_or_pack", "layer": "global", "project_id": null }` — symlink-safe external `SKILL.md` package OR multi-skill parent pack import (e.g. `3rd/matt`, skipping hidden `.` dirs). Returns `ImportedSkillReport` (`asset`, `scripts_tree_sha256`, `imported_ids`, `batch`, `batch_script_hashes`; scripts default to `untrusted`). Missing or empty directories return `400 invalid_skill_dir`.

### `POST /api/v1/capabilities/skills/:id/trust`
Body: `{ "layer": "global", "project_id": null, "trusted": true }` — Human gate trusting or revoking the current `scripts_tree_sha256`.

### `POST /api/v1/capabilities/skills/:id/read`
Body: `{ "subpath": "SKILL.md", "project_id": null, "bundle_hash": null, "caller_id": "run-1" }` — traversal-safe progressive disclosure read that increments `skill_telemetry`.

### `GET /api/v1/capabilities/bindings?project_id=<id>` | `POST /api/v1/capabilities/bindings` | `DELETE /api/v1/capabilities/bindings/:id`
Lists, upserts, or deletes 4-layer `CapabilityBinding` records (`Global`, `Project`, `Role`, `Bot`, `Task`).

### `POST /api/v1/capabilities/preview`
Body: `{ "project_id": "proj-demo", "role": "worker", "bot_id": null, "task_spec": null }` — returns `{ bundle, hot_context_md, estimated_tokens, budget_tokens }`.

---

## 10. Blackboard (Versioned CAS + FTS Search)

### `GET /api/v1/blackboard?namespace=<ns>`
Lists all entries in a namespace (`project:<project_id>`).

### `GET /api/v1/blackboard/get?namespace=<ns>&key=<key>`
Reads a single versioned entry.

### `POST /api/v1/blackboard/set`
Optimistic CAS write (`expected_version: 0` for new key; `409 cas_conflict` on mismatch).

### `GET /api/v1/blackboard/search?project_id=<id>&q=<query>&tier=<hot|warm|cold>&limit=20`
Full-text searches project memory and Blackboard entries.

---

## 11. Settings, Quota, Sleepytoken, Remote & Built-in LLM

### `GET /api/v1/config` / `POST /api/v1/config`
Reads or patches `Config` (including `hot_token_budget: 2500` and `scheduler` defaults).

### `POST /api/v1/llm/test`
Body: `{ "prompt": "Reply with OK" }`

### `GET /api/v1/quota` / `POST /api/v1/quota/probe`
Reads or refreshes quota snapshots.

### `POST /api/v1/sleepytoken/tick`
Body: `{ "project_id": "proj-demo" }`

### `POST /api/v1/remote/toggle`
Body: `{ "enabled": true, "password": "secret" }`

---

## 12. Orchestration Runs, Goal Alias, Multi-Layer Audit & Swarm Bus

All orchestration REST routes honor `Authorization: Bearer <TOKEN>` (when configured) and forward `X-Swarmoo-Worker-Token` into `DaemonCore::handle_request_with_token`. Human-only mutations reject Worker tokens with `403 forbidden_worker_action`; `audit` rejects missing/invalid tokens, L1 `deterministic_ratchet` submissions, authors, and non-RO origins with `403 untrusted_audit_origin`.

### `GET /api/v1/orchestrations?project_id=<id>&strategy=<boost|swarm|teamwork|goal>&status=<st>&limit=<n>`
Lists `OrchestrationRunSummary[]` (`strategy=goal` filters strictly by `entry_alias = "goal"`).

### `POST /api/v1/orchestrations`
Starts a `boost`, `swarm`, `teamwork`, or `goal` (normalized to `teamwork` with `entry_alias: "goal"`) run. Body: `OrchestrationStartSpec` (`strategy: "swarm"` requires non-empty `swarm_tasks: SwarmTaskSpec[]` with unique `local_task_id`, `title`, optional `deps`, `write_allowlist`, and `lane`). Returns `OrchestrationRunDetail`.

```bash
curl -s -X POST http://127.0.0.1:7788/api/v1/orchestrations \
  -H 'Content-Type: application/json' \
  -d '{"project_id":"proj-demo","strategy":"boost","objective":"Fix race condition","config":{"explore_candidates":2}}'

curl -s -X POST http://127.0.0.1:7788/api/v1/orchestrations \
  -H 'Content-Type: application/json' \
  -d '{"project_id":"proj-demo","strategy":"swarm","objective":"Split refactor","swarm_tasks":[{"local_task_id":"t1","title":"Refactor parser","deps":[],"write_allowlist":["src/a.rs"],"lane":"fast"},{"local_task_id":"t2","title":"Wire CLI","deps":["t1"],"write_allowlist":["src/b.rs"],"lane":"standard"}]}'
```

### `POST /api/v1/goals`
Direct alias delegating to `POST /api/v1/orchestrations` with `strategy` forced to `"goal"`. Requires at least one objective `CompletionCriterion` (`400 goal_requires_completion_criterion` otherwise).

```bash
curl -s -X POST http://127.0.0.1:7788/api/v1/goals \
  -H 'Content-Type: application/json' \
  -d '{"project_id":"proj-demo","objective":"Pass store tests","criteria":[{"kind":"clean_git_status"}]}'
```

### `GET /api/v1/orchestrations/:run_id`
Fetches full `OrchestrationRunDetail` (`summary`, `constraints`, `paused_cursor_json`, `audit_config_version`, `config`, `milestones`, `generations`, `latest_handoff`, `audit_verdicts`, `proposed_ratchets`, `worker_runs`, `external_artifacts_dir`).

### `POST /api/v1/orchestrations/:run_id/pause`
Pauses an active run cleanly, preserving worktrees and `paused_from_status`. Optional body: `{ "reason"?: "..." }`.

### `POST /api/v1/orchestrations/:run_id/resume`
Resumes from `paused`, `escalated`, or `stopped_by_limit`. Returns `409 pending_ratchet_approval` if a Planner `ProposedRatchet` awaits Human approval. Optional body: `{ "steering_note"?: "...", "add_constraints"?: ["..."], "budget_top_up"?: { "extra_rounds"?: 1, "extra_generations"?: 2, "extra_audit_attempts"?: 1, "extra_wall_clock_secs"?: 600, "extra_tokens"?: 50000 }, "retry_milestone_id"?: "ms-1" }`.

### `POST /api/v1/orchestrations/:run_id/cancel`
Cancels a run, preempts and reaps active Worker process groups, marks non-done tasks `escalated` (`pow_status: "cancelled"`), and releases **Scope Leases**.

### `POST /api/v1/orchestrations/:run_id/rotate`
Triggers manual **Context Generation** rotation and dual-layer handoff synthesis. Optional body: `{ "reason"?: "..." }`. Returns `GenerationHandoff`.

### `POST /api/v1/orchestrations/:run_id/plan`
Submits an initial Milestone plan or dynamic `ReplanProposal` (`PlanProposal`: `{ "milestones": MilestoneSpec[], "proposed_ratchets"?: ProposedRatchetDraft[], "summary"?: "..." }`). Permitted for Human or assigned `Planner` Worker token (`403 forbidden_security_downgrade` if Planner weakens floors; `409 immutable_completed_milestone` on completed milestones; `400 invalid_composition_depth` on nested composition).

### `POST /api/v1/orchestrations/:run_id/plan/approve`
Human approval/rejection of a plan in `awaiting_plan_approval` (atomic with User Inbox). Body: `{ "approved": true, "note"?: "..." }`.

### `POST /api/v1/orchestrations/:run_id/ratchets/:proposed_id/approve`
Human approval/rejection of a Planner `ProposedRatchet` (atomic with User Inbox). Body: `{ "approved": true, "note"?: "..." }`. Returns `ProposedRatchet`.

### `POST /api/v1/orchestrations/:run_id/milestones/:milestone_scope/audit`
Worker-token-authenticated (`X-Swarmoo-Worker-Token`) L2 (`spec_conformance`), L3 (`adversarial_audit`), or `challenge` verdict submission. Rejects missing/invalid tokens, L1 `deterministic_ratchet`, authors, and non-RO origins with `403 untrusted_audit_origin`.

```bash
curl -s -X POST http://127.0.0.1:7788/api/v1/orchestrations/<run_id>/milestones/ms-1/audit \
  -H 'Content-Type: application/json' \
  -H 'X-Swarmoo-Worker-Token: <64-hex-token>' \
  -d '{"layer":"spec_conformance","approved":false,"summary":"One blocker","findings":[{"severity":"blocker","file":"src/lib.rs","line":1,"rationale":"missing doc"}]}'
```

### `POST /api/v1/orchestrations/:run_id/milestones/:milestone_scope/findings/:attempt/:layer/:idx/adjudicate`
Human `accept` / `drop` adjudication for an audit finding (re-runs single completion gate). `:milestone_scope` may be a milestone ID, `__boost__` (standalone Boost), or a Swarm `local_task_id`. `layer` is `deterministic_ratchet | spec_conformance | adversarial_audit | challenge`. Body: `{ "adjudication": "drop", "note"?: "..." }`. Returns updated `AuditVerdict`.

### `GET /api/v1/orchestrations/:run_id/handoffs?generation=<N>&handoff_id=<id>`
Inspects a verified dual-layer `GenerationHandoff` (or `Failover` snapshot) by `generation` (`generation_to`), `handoff_id`, or latest when omitted. Regenerates missing external mirrors under `~/.swarmoo/projects/<project_id>/orchestrations/<run_id>/`.

### `GET /api/v1/orchestrations/:run_id/bus?channel=<ch>&since_seq=<n>&limit=<n>&mention=<target>`
Reads typed **Swarm Bus** messages (`SwarmBusMessage[]`) for a run.

### `POST /api/v1/orchestrations/:run_id/bus`
Posts a typed **Swarm Bus** message. `sender_id` is derived authoritatively from the caller principal (`"human"` or bound `worker_run_id`), and `content` is secret-redacted. Body: `{ "channel"?: "general", "kind": "assign|progress|done|challenge|handover|stall_alert|escalation", "content": "...", "mentions"?: ["worker-a"], "reply_to_seq"?: 1, "requires_ack"?: true }`. Returns `SwarmBusMessage`.

### `POST /api/v1/orchestrations/:run_id/bus/:seq/ack`
Explicitly acknowledges **Swarm Bus** message `#seq` for Stall Monitor tracking. Returns updated `SwarmBusMessage`.
