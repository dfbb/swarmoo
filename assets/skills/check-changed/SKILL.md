---
name: check-changed
description: Scoped verification covering modified code and dependent callers without running redundant full-repo suites.
default_mode: on_demand
allowed_tools: []
---

# Check Changed

Run the fastest authoritative verification that covers both your changed code and its dependent callers.

## Steps

1. Identify changed files (`git diff --name-only` or assigned `write_allowlist`) and trace every public caller affected by signature, schema, or behavior changes.
2. Run targeted unit/integration tests, type checks, or lints for each touched module and affected consumer.
3. Capture exact commands, exit codes, and concise stdout/stderr summaries (plus `git diff --stat`) for Proof-of-Work.
4. Do not run unrelated slow full-repo suites when CI handles them; flag any unverified cross-platform or deferred checks explicitly.
