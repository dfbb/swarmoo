# Unify Prompts, Skills, and Scenarios in a Filesystem-First Layered Capability Library

`swarmoo-prompts` previously allowed only flat global overrides of six hardcoded built-in roles, ignored YAML frontmatter fields at runtime while leaking them verbatim into a 1,500-token `hot_context.md`, had zero `Skill` concept, and let Project Template imports clobber global overrides. We replace it with an orthogonal dual-primitive capability library—`Prompt` (single role foundation with enforceable frontmatter) and `Skill` (composable `SKILL.md` + `references/` + `scripts/` modules supporting `always` and `on_demand` modes)—plus reusable `Scenario` bundles, stored filesystem-first (embedded builtins < `~/.swarmoo/` global < `<project>/.swarmoo/` project) with append-only version snapshots, SQLite binding/FTS5 indexing, a deterministic 4-layer merge chain (`Global -> Project/Scenario -> Bot/Role -> Task/Run`), progressive `skill_read` retrieval with hit telemetry, and unified management under `Settings -> Capabilities`.

## Considered Options

- **Single primitive merging `Prompt` and `Skill` into one entity**: Rejected to keep a clear conceptual distinction between a session's single role identity (`Prompt`) and its additive domain capabilities (`Skill`).
- **SQLite-first primary storage for skill/prompt bodies**: Rejected because plain-text `SKILL.md` directories are Git-reviewable, editor-friendly, and directly compatible with external `SKILL.md` ecosystems such as `3rd/orca-flow` and `~/.agents/skills`.
- **Promote Capabilities to a new top-level GUI navigation tab**: Rejected to preserve the minimal top-level navigation (`Projects | Bots | Chat | Kanban | Inbox | Settings`) while still providing rich unified editing, version rollback, external import, and per-level binding previews.

## Consequences

- In-flight tasks pin their resolved bundle hash immutably so live edits never corrupt running work, while rollbacks append a new version snapshot to preserve full audit history.
- `Bare Profile` continues blocking unmanaged host extensions/skills while explicitly mounting Swarmoo's managed capability library and exposing `skill_list`/`skill_read` via both MCP and `swarmoo` CLI.
