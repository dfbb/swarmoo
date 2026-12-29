# Swarmoo Multi-Agent Orchestration Implementation Plan

- **Governing Spec**: [`docs/ORCHESTRATION-STRATEGIES-SPEC.md`](ORCHESTRATION-STRATEGIES-SPEC.md)
- **Governing ADRs**: [ADR-0005](adr/0005-unified-teamwork-engine-goal-alias-and-external-artifacts.md), [ADR-0006](adr/0006-dual-layer-handoff-and-clean-room-multi-layer-audit.md)
- **Ticket Directory**: `.scratch/orchestration-strategies/issues/` (`01`–`13`)
- **Methodology**: Strict `/tdd` vertical slices (red-green-refactor against the highest deep-module seam; zero real-LLM flakiness in Layers A/B).

---

## 1. Ticket Dependency DAG

```mermaid
flowchart TD
    T01["01: Core Domain, IPC & Redaction"]
    T02["02: Store Schema v3 & Savepoints"]
    T03["03: Memory Rotation & Dual-Layer Handoff"]
    T04["04: Capabilities Prompts & Role Isolation"]
    T05["05: CLI Adapter Sandbox & Worktree Checkpoints"]
    T06["06: Daemon Security Prefactor & Layer 1 Audit"]
    T07["07: Daemon Boost & Swarm + Bus + Stall Monitor"]
    T08["08: Daemon Teamwork, Goal, Audits & Recovery"]
    T09["09: Local Web Debug API, api.md & HTTP Contracts"]
    T10["10: MCP 8 Worker-Safe Tools & Policy Gate"]
    T11["11: CLI orchestrate & goal Entry Alias"]
    T12["12: Desktop GUI Kanban Runs/Inbox & TUI Panel"]
    T13["13: mac-host Verification, Smoke & Docs Alignment"]

    T01 --> T02 & T03 & T04 & T05
    T02 & T03 & T04 & T05 --> T06
    T06 --> T07
    T07 --> T08
    T08 --> T09 & T10 & T11 & T12
    T09 & T10 & T11 & T12 --> T13
```

---

## 2. Wave Parallelism & Disjoint File / Crate Ownership

Every parallel wave has **100% disjoint file and crate ownership** so parallel `/tdd` workers never contend on the same file. Shared workspace manifest (`Cargo.toml` / `Cargo.lock`) changes are prohibited outside Wave 1 unless explicitly coordinated.

| Wave | Execution | Ticket | Owned Crates & Files (Exclusive Write Scope) | Blocked By |
| :--- | :--- | :--- | :--- | :--- |
| **Wave 1** | Sequential (expand) | `01-core-orchestration-domain-ipc-and-redaction` | `crates/swarmoo-core/src/{domain.rs, ipc.rs, i18n.rs, redact.rs, paths.rs, ops.rs, lib.rs, orchestration.rs}` + `crates/swarmoo-core/tests/*` + minimal 1-line mechanical compilation shims across downstream workspace crates (so Wave 1 passes `cargo test --workspace` and unblocks parallel Wave 2 `03`) | None |
| **Wave 2** | **4× Parallel** | `02-store-schema-v3-savepoints-and-orchestration-persistence` | `crates/swarmoo-store/src/{schema.rs, writer.rs, lib.rs, scheduler_store.rs, orchestration_store.rs}` + `crates/swarmoo-store/tests/*` | `01` |
| **Wave 2** | **4× Parallel** | `03-memory-rotation-dual-layer-handoff-and-hot-projection` | `crates/swarmoo-memory/src/{lib.rs, rotation.rs, handoff.rs}` + `crates/swarmoo-memory/tests/*` | `01` |
| **Wave 2** | **4× Parallel** | `04-capabilities-orchestration-prompts-and-role-isolation` | `assets/prompts/{challenger.md, spec_auditor.md, adversarial_auditor.md, handoff_distiller.md, planner.md, worker.md, admin.md, reviewer.md, final_reviewer.md}`, `crates/swarmoo-capabilities/src/{builtins.rs, merge.rs, lib.rs}` + `crates/swarmoo-capabilities/tests/*` | `01` |
| **Wave 2** | **4× Parallel** | `05-runtime-sandbox-agy-cli-policy-and-worktree-checkpoints` | `crates/swarmoo-cli-adapter/src/{headless.rs, profile.rs}`, `crates/swarmoo-worktree/src/{git.rs, lib.rs}` + their crate tests + 1-line `worker_token: None` call-site shim in `crates/swarmoo-daemon/src/scheduler.rs` (disjoint from Wave 2 siblings `02`/`03`/`04`) | `01` |
| **Wave 3A** | Sequential | `06-daemon-security-prefactor-layer1-antitamper-and-worker-preemption` | `crates/swarmoo-daemon/src/**` (excluding `debug_api.rs`) + `crates/swarmoo-daemon/tests/**` (excluding `debug_api_contract.rs`) | `02`, `03`, `04`, `05` |
| **Wave 3B** | Sequential | `07-daemon-boost-and-swarm-strategies-with-bus-and-stall-monitor` | `crates/swarmoo-daemon/src/**` (excluding `debug_api.rs`) + `crates/swarmoo-daemon/tests/**` (excluding `debug_api_contract.rs`) | `06` |
| **Wave 3C** | Sequential | `08-daemon-teamwork-goal-handoff-multilayer-audit-and-recovery` | `crates/swarmoo-daemon/src/**` (excluding `debug_api.rs`) + `crates/swarmoo-daemon/tests/**` (excluding `debug_api_contract.rs`) | `07` |
| **Wave 4** | **4× Parallel** | `09-debug-api-spec-sync-and-http-contract-tests` | `crates/swarmoo-daemon/src/debug_api.rs`, `docs/api.md`, `crates/swarmoo-daemon/tests/debug_api_contract.rs` | `08` |
| **Wave 4** | **4× Parallel** | `10-mcp-8-orchestration-tools-and-policy-enforcement` | `crates/swarmoo-mcp/src/**` + `crates/swarmoo-mcp/tests/**` | `08` |
| **Wave 4** | **4× Parallel** | `11-cli-orchestrate-and-goal-alias` | `crates/swarmoo/src/**` + `crates/swarmoo/tests/**` | `08` |
| **Wave 4** | **4× Parallel** | `12-gui-kanban-runs-inbox-cards-and-tui-panel` | `crates/swarmoo-gui/**` + `crates/swarmoo-tui/**` | `08` |
| **Wave 5** | Sequential (gate) | `13-mac-host-verification-gui-smoke-and-docs-alignment` | `docs/ARCHITECTURE.md` (plus `mac-host` full workspace verification, GUI visual smoke, and `/tmp` sandbox smoke) | `09`, `10`, `11`, `12` |

---

## 3. Build & Verification Gates (`AGENTS.md` Rules 1–3)

1. **Per-Ticket TDD Gate (Waves 1–4)**:
   - Write failing behavioral tests at the module's public interface first (red), implement minimal production code (green), refactor for depth/locality, and verify crate-level tests pass with zero warnings.
   - All Rust builds and tests run natively on **`mac-host`** (never leave stale Linux `target/` artifacts in the shared workspace):
     ```bash
     cargo-reclaim . --all --yes && ulimit -n 4096 && cargo test -p <crate> --offline --quiet
     ```
2. **Wave-Boundary Workspace Gate (After Waves 1, 2, 3C, 4, and 5)**:
   ```bash
   cargo-reclaim . --all --yes && ulimit -n 4096 && cargo test --workspace --offline --quiet
   ```
3. **Mandatory 3-Way GUI ↔ Debug API Sync Gate (`AGENTS.md` Rule 1)**:
   - Wave 4 is not marked complete until `09` (`debug_api.rs` + `docs/api.md` + `debug_api_contract.rs`) and `12` (`swarmoo-gui`) both land green and `13` confirms 1:1 route parity and live `GET /api.md` contract verification.
4. **Secrets & Loopback Security Gate (`AGENTS.md` Rule 3)**:
   - Confirm zero OAuth tokens/API keys are read, persisted, or logged across worker JSONL, `error_summary`, SQLite, external handoff/audit mirrors, or `Swarm Bus`.
   - Confirm Local Web Debug API binds strictly to `127.0.0.1` with wildcard CORS disabled by default.
