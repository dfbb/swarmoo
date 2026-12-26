# Swarmoo Local Web Debug API (`api.md`)

Swarmoo Daemon exposes a local HTTP/1.1 debugging and automation API on **`http://127.0.0.1:7788`** (strictly loopback-only).

Every GUI action, Bot terminal screen inspection, terminal input injection, Swarm orchestration workflow, and configuration update can be executed directly over HTTP by `curl`, scripts, or AI agents.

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

- Bind address is always `127.0.0.1` (never exposed to LAN/WAN).
- When `SWARMOO_DEBUG_API_TOKEN` is set, all `/api/v1/*` routes require `Authorization: Bearer <TOKEN>`.
- `GET /api.md` and `OPTIONS` preflight (when CORS is enabled) remain readable for self-discovery.

---

## Response Envelope

- **Success**: HTTP `200 OK` with JSON body (or `text/markdown` for `/api.md`, `text/plain` for `terminal?format=text` / `ansi`, `text/event-stream` for `/api/v1/events/stream`).
- **Error**: HTTP `4xx`/`5xx` with `{ "error": { "code": "<machine_code>", "message": "<details>" } }`.

---

## 1. Health, Snapshot & Self-Discovery

### `GET /api.md`
Returns this API documentation in Markdown.

### `GET /api/v1/health`
Returns daemon liveness, PID, version, and bound Debug API port.

```bash
curl -s http://127.0.0.1:7788/api/v1/health
```

### `GET /api/v1/snapshot`
Returns the full `WorkspaceSnapshot` (projects, bots, tasks, user_inbox, quota, remote) identical to what the GUI renders.

```bash
curl -s http://127.0.0.1:7788/api/v1/snapshot | jq '{projects: (.projects|length), bots: (.bots|length), tasks: (.tasks|length)}'
```

---

## 2. Universal IPC Pass-Through & Event Stream

### `POST /api/v1/ipc`
Executes **any** `swarmoo_core::IpcRequest` directly as JSON and returns the exact `IpcResponse` JSON. Guarantees 100% parity with every daemon/GUI capability.

```bash
curl -s -X POST http://127.0.0.1:7788/api/v1/ipc \
  -H 'Content-Type: application/json' \
  -d '"Ping"'
```

### `GET /api/v1/events?since=<seq>&limit=<n>`
Cursor-based event polling (daemon keeps the last 512 events in memory). Returns `{ "latest_seq": 42, "events": [{ "seq": 41, "event": ... }] }`.

### `GET /api/v1/events/stream`
Server-Sent Events (`text/event-stream`) streaming live `IpcEvent` JSON frames (`BotStateChanged`, `ChatMessageAdded`, `InboxChanged`, `TaskChanged`, `PtyOutput`, etc.).

---

## 3. Projects & Templates

### `GET /api/v1/projects`
Lists all registered projects.

### `POST /api/v1/projects`
Creates or updates a project (automatically creates its default `Admin` bot if new).

Body:
```json
{
  "id": "proj-notepad",
  "name": "MacNotepad",
  "primary_repo_path": "/Users/dfbb/Sites/agents/tmp",
  "jrpg_theme": "office",
  "safety_mode": "tiered"
}
```
(`id`, `readonly_repos`, `jrpg_theme`, `safety_mode`, `template_source`, `config_json` are optional and use sensible defaults: `jrpg_theme: "office"`, `safety_mode: "tiered"`.)

### `DELETE /api/v1/projects/:project_id`
Deletes a project and tears down its bots.

### `POST /api/v1/projects/:project_id/template/export`
Body: `{ "dest": "/path/to/template.zip" }`

### `POST /api/v1/templates/import`
Body: `{ "src": "/path/to/template.zip", "repo_path": "/path/to/new/repo" }`

---

## 4. Bots & Live Terminal Control

### `GET /api/v1/bots?project_id=<id>`
Lists bots (all projects, or filtered by `project_id`).

### `POST /api/v1/bots`
Spawns a new Bot (allocating an isolated git worktree + dedicated PTY).

Body:
```json
{
  "project_id": "proj-notepad",
  "nickname": "Alice",
  "engine": "codex",
  "role": "worker",
  "model_slot": "coder",
  "mcp_enabled": true,
  "bare_profile": false
}
```
- `engine`: `"claude_code" | "codex" | "agy" | "open_code" | "pi" | "dsh_tui"`
- `role` (optional, default `"worker"`): `"admin" | "planner" | "worker" | "reviewer"`
  - Role defaults (when `model_slot` / `bare_profile` are omitted):
    - `admin`: `model_slot: "planner"`, `bare_profile: false`, primary repo, read-write
    - `planner`: `model_slot: "planner"`, `bare_profile: false`, primary repo, read-only (`planner.md`)
    - `worker`: `model_slot: "coder"`, `bare_profile: true`, isolated git worktree, read-write
    - `reviewer`: `model_slot: "reviewer"`, `bare_profile: true`, primary repo, read-only
- `model_slot` (optional, defaults to role's default slot): `"planner" | "coder" | "reviewer" | "automation_summarizer"`
- `safety_mode` (optional, inherits Project's `safety_mode`): `"tiered" | "yolo"`
- `mcp_enabled` (optional, default `true`), `bare_profile` (optional, defaults to role's default), `worktree_slug` (optional; auto-allocated for `worker` bots in git repos with commits), `branch` (optional).

### `POST /api/v1/bots/:bot_id/restart`
Restarts a stopped/errored Bot session in its PTY.

### `POST /api/v1/bots/:bot_id/teardown`
Stops a Bot's PTY session while preserving its record.

### `DELETE /api/v1/bots/:bot_id`
Tears down and deletes a Bot.

### `GET /api/v1/bots/:bot_id/terminal?format=json|text|lines|ansi&tail=100`
Inspects the Bot's live VT terminal buffer (`swarmoo_vt::Terminal`) without attaching an interactive TTY.

- `format=json` (default): returns `{ bot_id, nickname, engine, state, running, cols, rows, cursor_col, cursor_row, is_alt_screen, scrollback_len, screen, lines, ansi_replay }`.
- `format=text`: returns clean rendered plain text (`text/plain`) from recent scrollback + active screen.
- `format=lines`: returns `{ bot_id, state, running, lines: [...] }`.
- `format=ansi`: returns raw ANSI VT replay (`text/plain`).
- `tail` (default `100`, max `1000`): number of trailing lines across scrollback + active screen.

```bash
curl -s "http://127.0.0.1:7788/api/v1/bots/<BOT_ID>/terminal?format=text&tail=60"
```

### `POST /api/v1/bots/:bot_id/input`
Injects text, Enter, special keys, or raw bytes into the Bot's live PTY (automatically applies bracketed paste when enabled by the CLI, chunks writes under `MAX_CANON`, and returns total `sent_bytes`).

Body (all fields optional, applied in order: `raw_base64`, `text`, `enter`, `keys`):
```json
{
  "text": "Please implement the save dialog",
  "enter": true,
  "keys": ["Down", "Enter"]
}
```
Supported key names (case-insensitive):
- Navigation/control: `"Enter"`, `"Tab"`, `"Backspace"`, `"Escape"`, `"Up"`, `"Down"`, `"Left"`, `"Right"`, `"Home"`, `"End"`, `"PageUp"`, `"PageDown"`, `"Delete"`, `"Space"`
- Ctrl combinations: `"Ctrl+C"`, `"Ctrl+D"`, `"Ctrl+Z"`, `"Ctrl+L"`, `"Ctrl+A"`, `"Ctrl+E"`, `"Ctrl+U"`, `"Ctrl+W"` (any `"Ctrl+<A-Z>"`)

### `POST /api/v1/bots/:bot_id/resize`
Body: `{ "cols": 120, "rows": 36 }`

### `POST /api/v1/bots/:bot_id/wait`
Blocks until a condition holds or `timeout_ms` elapses — avoids manual sleep loops.

Body:
```json
{
  "state_in": ["idle", "waiting_human"],
  "contains_text": "Done",
  "not_contains_text": "Thinking",
  "chat_after_id": "msg-...",
  "project_id": "proj-notepad",
  "channel_id": "main",
  "timeout_ms": 30000,
  "poll_ms": 250
}
```
Returns:
```json
{
  "matched": true,
  "elapsed_ms": 1420,
  "bot_state": "idle",
  "running": true,
  "terminal_tail": "...",
  "new_chat_messages": []
}
```

---

## 5. Project Chat

### `GET /api/v1/chat?project_id=<id>&channel_id=main&limit=50`
Lists the most recent `limit` chat messages in chronological order for `#main` or a task swarm channel (`swarm:<task_id>`).

### `POST /api/v1/chat`
Posts a chat message (supports local `@all`, `@everyone`, `@所有人`, `@BotNickname`, `@claude`, `@codex`, `@agy` and project-qualified `@<project_id_or_name>:<bot_id_or_nickname>` or `/` event routing & wakeups, both cross-project and when posting directly into that project, including CJK punctuation boundaries). When `sender_id` resolves to a bot from a different project, the wake label is prefixed with `<src_project_id>:<nickname>`, reply hints include `@<nickname>`, and posts with zero explicit mentions default-wake the destination project's `Admin`.

Body:
```json
{
  "project_id": "proj-notepad",
  "channel_id": "main",
  "sender_id": "human",
  "content": "@all Please review the architecture on Blackboard."
}
```
(`channel_id` defaults to `"main"`, `sender_id` defaults to `"human"`.)

---

## 6. Inbox (Human & Bot)

### `GET /api/v1/inbox?scope=user|bot&project_id=<id>&bot_id=<id>`
Lists Inbox items (`scope` defaults to `"user"`; invalid `scope` returns `400 invalid_input`). When `scope="bot"`, omitting `bot_id` returns all bot inbox items for `project_id` (or all projects if omitted), and `bot_id` accepts either an exact bot ID or a project-local nickname.

### `POST /api/v1/inbox`
Creates a new Inbox item (`InboxNew` JSON, with optional `sender_bot_id` for peer/cross-project reply attribution). For `scope: "bot"`, `target_bot_id` is required (`400 invalid_input` when missing/blank; `404 not_found` when unresolvable) and accepts an exact bot ID, a case-insensitive project-local nickname, or cross-project `<project_id_or_name>:<bot_id_or_nickname>` (also `/`); `target_bot_id` is normalized to the canonical bot ID and `project_id` is always normalized to the target bot's project before storage. Stopped/`done`/`error` target bots are woken automatically (including cross-project reply instructions when sender and target belong to different projects, plus internal `task pow` / `task review` wakeups).

### `POST /api/v1/inbox/:item_id/resolve`
Approves, rejects, or resolves an Inbox item (also unblocks any waiting PATH/git shim gate or forwards confirmation/cancel keys to a waiting `cli_prompt` PTY prompt).

Body:
```json
{
  "approved": true,
  "note": "Approved via Web Debug API"
}
```

---

## 7. Kanban Tasks, PoW & Cross-Bot Review

### `GET /api/v1/tasks?project_id=<id>`
Lists Kanban tasks (all projects, or filtered by `project_id`).

### `POST /api/v1/tasks`
Creates or updates a task (`TaskSpec` JSON; `id` auto-generated if omitted, `status` defaults to `"pending"`).

Body:
```json
{
  "project_id": "proj-notepad",
  "title": "Build AppKit text editor window",
  "assignee_bot_id": "bot-...",
  "reviewer_bot_id": "bot-...",
  "status": "pending",
  "deps": []
}
```

### `POST /api/v1/tasks/:task_id/pow`
Submits Proof of Work (`PowEvidence`) for a task, transitioning it to `ready_for_review`.

Body:
```json
{
  "commands": [
    {
      "command": "swift test",
      "exit_code": 0,
      "summary": "Executed 4 tests, with 0 failures"
    }
  ],
  "diff_stat": "2 files changed, 140 insertions(+)",
  "notes": "Implemented document editor with open/save and unit tests"
}
```

### `POST /api/v1/tasks/:task_id/review`
Submits a review verdict (`approved: true` merges the worker's worktree branch into the primary repo, marks the task `done`, and returns `409 Conflict` with `merge_conflict` if merge conflicts occur; `approved: false` routes to `rework` after requiring `file:line` evidence).

Body:
```json
{
  "approved": true,
  "findings": "Clean AppKit structure and all tests pass."
}
```

---

## 8. Blackboard (Versioned CAS + FTS Search)

### `GET /api/v1/blackboard?namespace=<ns>`
Lists all entries in a namespace (e.g. `project:<project_id>`).

### `GET /api/v1/blackboard/get?namespace=<ns>&key=<key>`
Gets a single key with its current `version` and `value_json`.

### `POST /api/v1/blackboard/set`
Performs an optimistic CAS write (`expected_version: 0` for new key; returns `409 Conflict` on version mismatch).

Body:
```json
{
  "namespace": "project:proj-notepad",
  "key": "architecture",
  "expected_version": 0,
  "value_json": "{\"stack\":\"SwiftPM+AppKit\"}",
  "updated_by": "human"
}
```

### `GET /api/v1/blackboard/search?project_id=<id>&q=<query>&tier=<hot|warm|cold>&limit=20`
Full-text searches project memory and Blackboard entries.

---

## 9. Settings, Prompts, Quota, Sleepytoken, Remote & Built-in LLM

### `GET /api/v1/config` / `POST /api/v1/config`
Reads or patches `Swarmoo` configuration (`ConfigPatch`, including `locale`, `default_safety_mode`, `model_tiering`, `sleepytoken`, `custom_llm_api`, `reset_card_hooks`, `reserve_percent`).

Each `model_tiering.<slot>` (`planner`, `coder`, `reviewer`, `automation_summarizer`) supports:
- `model`: fallback model name (empty/`"default"` omits `--model`/`-m`).
- `allow_flagship`: whether flagship models are permitted.
- `effort`: optional reasoning effort (`--effort <level>` for Claude/AGY, `-c model_reasoning_effort="<level>"` for Codex).
- `engine_models`: optional per-engine model map (`{ "claude_code": "...", "codex": "...", "agy": "..." }`) that overrides `model` safely per engine inside a shared slot.

Example configuring built-in DeepSeek LLM (reads `$DEEPSEEK_TOKEN` from environment at runtime; never stores secret on disk):
```bash
curl -s -X POST http://127.0.0.1:7788/api/v1/config \
  -H 'Content-Type: application/json' \
  -d '{
    "custom_llm_api": {
      "base_url": "https://api.deepseek.com/chat/completions",
      "model": "deepseek-chat",
      "api_key_env": "DEEPSEEK_TOKEN"
    }
  }'
```

### `POST /api/v1/llm/test`
Sends a test prompt through the configured `custom_llm_api` (`CustomSummarizerClient`) to verify connectivity.

Body: `{ "prompt": "Reply with OK" }`

### `GET /api/v1/prompts`
Lists all editable prompt templates (`PromptRecord[]`).

### `POST /api/v1/prompts/:role`
Saves edited prompt content: `{ "content": "..." }`.

### `POST /api/v1/prompts/:role/reset`
Resets a role prompt back to the embedded default.

### `POST /api/v1/prompts/export` / `POST /api/v1/prompts/import` / `POST /api/v1/prompts/rollback`
- Export: `{ "dest": "/tmp/prompts.zip" }`
- Import: `{ "src": "/tmp/prompts.zip" }`
- Rollback: `{ "backup_name": "<name>" }`

### `GET /api/v1/quota` / `POST /api/v1/quota/probe`
Reads latest quota snapshots or triggers an immediate quota probe.

### `POST /api/v1/sleepytoken/tick`
Body: `{ "project_id": "proj-notepad" }`

### `POST /api/v1/remote/toggle`
Body: `{ "enabled": true, "password": "secret" }`

---

## 10. Typical AI Debugging Playbook

1. Discover routes: `curl -s http://127.0.0.1:7788/api.md`
2. Inspect live state: `curl -s http://127.0.0.1:7788/api/v1/snapshot`
3. Create project & spawn 3 bots (`claude_code`, `codex`, `agy`) via `POST /api/v1/projects` and `POST /api/v1/bots`.
4. Wait until each bot reaches `idle`: `POST /api/v1/bots/:id/wait` with `{ "state_in": ["idle"], "timeout_ms": 45000 }`.
5. Read any bot's clean screen: `GET /api/v1/bots/:id/terminal?format=text&tail=60`.
6. Dispatch work via `POST /api/v1/chat` (`@all ...`) or `POST /api/v1/tasks`.
7. If a bot asks for interactive confirmation in its TUI, inspect `/terminal` and send `{ "keys": ["Enter"] }` via `POST /api/v1/bots/:id/input`.
8. Check `/api/v1/inbox` and resolve approvals via `POST /api/v1/inbox/:id/resolve`.
9. Verify Blackboard (`GET /api/v1/blackboard`), submit PoW (`POST /api/v1/tasks/:id/pow`), and review/merge (`POST /api/v1/tasks/:id/review`).
