# Normalize Goal into the Unified Teamwork Engine and Store Orchestration Artifacts Outside Git Worktrees

Swarmoo supports both multi-day **Teamwork** runs and single-objective **Goal** runs, which share identical **Milestone** checkpointing, **Context Generation** rotation, **Generation Handoff** verification, **Independent Audit**, quota failover, and boot crash-reconciliation invariants. We normalize `Goal` directly at the entry interface into the unified `Teamwork` orchestration engine (preserving `entry_alias = "goal"` solely for UI badges and telemetry, with zero separate state machine or schema tables), and mirror human-readable plans, handoffs, and audit reports outside the Git **Worktree** under `~/.swarmoo/projects/<project_id>/orchestrations/<run_id>/` while SQLite WAL v3 remains the single authoritative store.

## Considered Options

- **Build a dedicated `Goal` state machine alongside `Teamwork`**: Rejected because duplicating generation rotation, audit provenance enforcement, quota pause/resume, and crash reconciliation doubles state-machine drift and maintenance surface for what is structurally a single-objective `Teamwork` configuration.
- **Write handoff, plan, and audit Markdown files inside the Project Git repository or Worktree**: Rejected because in-tree orchestration artifacts pollute `git diff` and pull requests, collide with `.swarmoo/**` write locks, and expose audit verdicts and handoff truth to tampering by executing **Workers**.

## Consequences

- `Goal` requests require at least one objective **Completion Criterion**, synthesize a single **Milestone** by default (`auto_decompose: false`), and default to `L1+L2` audits when `RatchetPass` is present or `L1+L2+L3` otherwise—then flow through the exact `Teamwork` engine and recovery paths unchanged.
- External artifact mirrors remain human-inspectable on disk and via CLI/Debug API/GUI without entering Git staging, and can be deterministically regenerated from SQLite WAL v3 if removed or truncated.
