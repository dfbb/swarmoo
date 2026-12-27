# Move Orchestration Invariants to a Deterministic Scheduler with Risk Lanes

Swarmoo previously auto-spawned a hardcoded `ClaudeCode` `Admin Bot` per project and pushed dependency ordering, review policy, and stall handling into LLM prompt prose, leaving `BlackboardTask.deps` and `TaskStatus::Blocked` unused at runtime. Drawing from `3rd/orca-flow`, we move scheduling authority into a deterministic Daemon `Scheduler` that distinguishes resident `Bots` from task-scoped `Workers`, removes mandatory default `Admin` spawning, and enforces five code-level invariants: Risk Lanes (`Fast` / `Standard` / `Full` with optional dual-engine race), cycle-checked task DAG gating, scope/path concurrency leases, structured `BLOCKER`/`NIT` heterogeneous review with a hard round cap and mutually exclusive review layers, and trusted Daemon-executed `Ratchet` checks.

## Considered Options

- **Keep mandatory `Admin Bot` as LLM orchestrator and add stronger prompt rules**: Rejected because LLM coordinators burn latency and tokens on deterministic state transitions, drift on review caps and dependency ordering, and create a single-bot bottleneck.
- **Remove resident `Bots` completely in favor of ephemeral `Workers` only**: Rejected because interactive human-to-Bot exploration, design dialogue, and peer collaboration remain core Swarmoo workflows.

## Consequences

- Engine routing for `Workers`, heterogeneous `Reviewers`, and `Full`-lane races resolves dynamically from configuration plus installed host CLIs instead of hardcoded `ClaudeCode`/`Codex` pairs; single-engine hosts warn on `Standard` review fallback and require human confirmation for `Full` races.
- `Ratchet` commands execute only when declared by humans or trusted project config (`Scenario`, `Task`, or repo `.swarmoo/ratchets.yaml`), never automatically from untrusted imported `Skills`.
