# Use Dual-Track Execution: Interactive PTY for Resident Bots, Headless Subprocesses for Workers

Short-lived `Workers` previously suffered high cold-start fragility, 100ms SQLite polling, 512-byte bracketed-paste fragmentation, screen-scraping false positives, and modal spam when forced through interactive PTYs. We adopt a dual-track runtime: resident `Bots` remain bound 1:1 to interactive PTYs (preserving live GUI/TUI/Remote terminals, Ctrl+C hard interrupts, and interactive human sessions), while task-scoped `Workers` and `Reviewers` execute as headless structured CLI subprocesses (`claude -p`, `codex exec --json`, `agy -p`) driven by `tokio::sync::Notify`, with structured stdout/event projection into read-only client terminal views, session resume for rework rounds, and clean process-group cancellation.

## Considered Options

- **All-PTY with event-driven dispatch and context-fingerprint warm pool**: Dropped after user review because interactive PTY screen scraping and terminal paste injection remain inherently fragile for autonomous batch task execution when native CLIs already provide headless structured modes.
- **All-Headless (removing interactive PTYs for resident `Bots` too)**: Rejected because interactive human-to-Bot exploration, direct keyboard takeover, and live terminal interaction remain core Swarmoo capabilities.

## Consequences

- `Worker` completion, exit codes, token/cost telemetry, and error states come directly from process exit and structured streams instead of screen-scraping heuristics (`StateDetector` / `PromptTracker` apply strictly to interactive `Bot` PTYs).
- Tier-2 CLIs that lack a headless flag can cleanly fall back to a dedicated task PTY or report unsupported headless capability explicitly.
- Rework reuses the native CLI session ID (`--resume` / `codex exec resume`) whenever supported, avoiding warm PTY pool complexity and eliminating cross-task context leakage by construction.
