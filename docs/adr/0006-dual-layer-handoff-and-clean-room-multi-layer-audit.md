# Separate Deterministic Truth from LLM Distillation in Generation Handoffs and Enforce Clean-Room Multi-Layer Audits

Long-horizon **Teamwork** runs fail silently when an LLM summarizes its own progress unchecked (dropping constraints, fabricating completed **Milestones**, or self-approving regressions) or when an autonomous Planner executes unvetted shell commands. We split **Generation Handoffs** into an immutable Daemon-synthesized Deterministic Truth layer (verified by SHA-256 and a strict generation-entry partition fence) paired with a bounded, read-only Distiller layer that degrades cleanly to pure Deterministic Truth on timeout or failure; enforce a 3-layer **Independent Audit** where Layer 1 (`DeterministicRatchet`) is Daemon-exclusive and Layers 2 (`SpecConformance`) and 3 (`AdversarialAudit`) run as separate clean-context (`resume_session_id = None`), read-only, non-author **Workers** authenticated via Daemon-minted ephemeral per-Worker tokens, immediately persisted `cli_session_id` provenance, and immutable `(diff_digest, base_commit_sha, audit_config_version)` snapshot binding; and gate every Planner-proposed shell command behind `ProposedRatchet` human approval in the User **Inbox** (aligned with ADR-0002).

## Considered Options

- **Single LLM-generated free-form `handoff.md`**: Rejected because a single summarization hallucination can drop hard constraints, resurrect completed milestones, or carry secrets across **Context Generations**.
- **Reuse the author session, trust client-declared `caller_run_id`, or allow one combined reviewer to submit Layers 1–3**: Rejected because shared context induces self-review blindness, untrusted client IDs allow spoofing another active auditor over IPC/HTTP, and unpinned tree digests allow post-crash TOCTOU approval of modified code.
- **Auto-execute Planner-proposed shell commands as trusted Ratchets**: Rejected because Planner output is untrusted LLM text and violates ADR-0002's trust boundary for Daemon-executed shell commands.

## Consequences

- At every generation-entry transition, the Daemon verifies SHA-256 integrity, exact completed/remaining ID partitioning against SQLite, preserved hard constraints, and zero secret patterns in distilled text before dispatching; Distiller timeouts or errors never block rotation, and secrets are scrubbed before first persistence via `swarmoo_core::redact_secrets`.
- Any Layer 2/3 or Challenger verdict lacking a valid Daemon-authenticated Worker token for that exact assignment, matching an author `run_id` or `cli_session_id`, coming from a non-read-only caller, or submitting Layer 1 externally fails deterministically with `403 untrusted_audit_origin`.
- Human-only controls (approving plans, approving `ProposedRatchet`s, adjudicating findings, resolving User **Inbox** items) require an authenticated human principal and execute atomically with Inbox status updates, so Workers can never self-approve shell commands or drop their own `BLOCKER`s.
