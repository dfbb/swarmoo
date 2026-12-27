---
name: tdd-seam
description: Interface-first red-green-refactor workflow writing failing tests at public module seams before minimal implementation.
default_mode: on_demand
allowed_tools: []
---

# TDD Seam

Drive behavior changes test-first through public module seams instead of testing private internals.

## Loop

1. Confirm the public interface seam and expected behavior from the spec or contract (independent source of truth, never tautological).
2. Write one failing test covering a single vertical slice at that seam.
3. Implement only the minimal code needed to turn the test green.
4. Repeat slice by slice; avoid mock drift and never write all tests horizontally before any implementation.
5. Keep tests readable as specifications that survive internal refactors.
