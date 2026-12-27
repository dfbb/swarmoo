---
name: deslop
description: Pre-review cleanup removing redundant comments, speculative abstractions, unused code, and weak defensive clutter.
default_mode: on_demand
allowed_tools: []
---

# Deslop

Inspect your diff before submitting Proof-of-Work and strip low-value clutter while keeping behavior intact.

## Checklist

1. Remove dead code, unused imports, debug prints, and leftover scratch files.
2. Delete obvious "how" comments; keep at most one concise "why" line where a hidden constraint exists.
3. Collapse speculative abstractions, unnecessary wrappers, and redundant error-swallowing branches on trusted internal paths.
4. Flatten deep nesting with early returns and confirm no unrelated files were modified.
5. Re-run the scoped checks after cleanup so Proof-of-Work matches the final diff.
