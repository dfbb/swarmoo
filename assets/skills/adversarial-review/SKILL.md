---
name: adversarial-review
description: Structured read-only review checklist separating proven BLOCKER (file:line) defects from optional NIT notes.
default_mode: on_demand
allowed_tools: []
---

# Adversarial Review

Actively try to break the change on real correctness, security, and contract paths without nitpicking style.

## Focus Areas

1. **Contract & intent**: Behavior matches spec, task boundaries, and dependent callers across slices.
2. **Failure & boundary paths**: Invalid inputs, partial failures, rollback windows, stale state, concurrency races, and path/symlink traversal.
3. **Security & secrets**: Zero leaked credentials, unvalidated paths, or unintended write permissions.
4. **Proof strength**: Reject tautological assertions, weakened tests, or claims unsupported by executed checks.

## Verdict Format

- **`BLOCKER`**: Proven bug or deterministic failure path with exact `file:line`, reproduction reasoning, and fix direction.
- **`NIT`**: Optional improvement or pre-existing baseline debt (never blocks acceptance).
- Recommend a deterministic test or **Ratchet** whenever a blocking defect class can be caught mechanically.
