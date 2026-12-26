# Swarmoo Repository Rules (`AGENTS.md`)

## 1. Mandatory GUI ↔ Local Web Debug API Synchronization

Every change to `crates/swarmoo-gui` that adds, removes, or changes any user-facing action, workflow, or view-model behavior **MUST** synchronously update all three of the following in the same change set:

1. **Daemon Local Web Debug API** (`crates/swarmoo-daemon/src/debug_api.rs`, bound to `127.0.0.1:7788`): expose or update the matching REST endpoint and/or `IpcRequest` payload so every GUI action can be driven headless over HTTP.
2. **Embedded API Spec** (`docs/api.md`, served live at `GET /api.md`): update endpoint paths, request/response schemas, and `curl` examples.
3. **API Contract Tests** (`crates/swarmoo-daemon/tests/debug_api_contract.rs`): add or update automated HTTP integration tests verifying the new/changed endpoint end-to-end.

No GUI PR or task may be marked complete if the Web Debug API, `docs/api.md`, and `debug_api_contract.rs` are out of sync.

## 2. Build & Test Environment

- Run `cargo-reclaim . --all --yes` before Rust builds.
- On macOS host development (`mac-host`), run `ulimit -n 4096 && cargo test --workspace --offline --quiet` and build macOS binaries natively on `mac-host` (never leave stale Linux `target/` artifacts in the shared workspace).
- Keep the binary self-contained: all fonts, pixel assets, prompts, manifests, web SPA assets, and `docs/api.md` are embedded in the final executable.

## 3. Secrets & Account Safety

- Never read, persist, or log user OAuth tokens or API keys (e.g. `DEEPSEEK_TOKEN`). Optional built-in LLM credentials are referenced strictly by environment variable name (`api_key_env`).
- Local Web Debug API must bind strictly to `127.0.0.1` (never `0.0.0.0`), with wildcard CORS disabled by default unless explicitly opted in via `--debug-api-cors` / `SWARMOO_DEBUG_API_CORS=1`.

## 4. Prompt & Review Discipline

- Swarm orchestration prompts under `assets/prompts/` follow `3rd/agy-swarm` coordination patterns.
- Code review fixes should remain minimal and surgical: fix real bugs and contract violations without over-engineering or redundant defensive code.
