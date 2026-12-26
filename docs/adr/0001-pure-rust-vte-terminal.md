# Use Pure-Rust `vte` as the Sole Terminal Emulation Implementation

Swarmoo previously declared a dual-backend terminal emulation seam (`ghostty-vt-sys` FFI + pure-Rust `vte` fallback) in `docs/ARCHITECTURE.md` §§2.2–2.3, but the FFI adapter was never implemented beyond a single uncalled `ghostty_version()` symbol while `swarmoo-vt::Terminal::backend_name()` falsely reported `"libghostty-vt"` whenever a static library was staged. We delete `crates/ghostty-vt-sys` and `crates/swarmoo-vt/build.rs`, making the pure-Rust `vte` ring-grid engine the sole, honest implementation behind `swarmoo-vt::Terminal`.

## Considered Options

- **Keep `ghostty-vt-sys` and implement a real `libghostty-vt` FFI adapter**: Rejected for now because it requires maintaining Zig/prebuilt static library toolchains across macOS, Linux, and Windows CI while the pure-Rust `vte` implementation already satisfies `RenderFrame`, OSC detection, and `<50ms` 10k-line scrollback contracts.

## Consequences

- Workspace drops from 16 to 15 crates with zero C/Zig build-script probing for terminal emulation.
- If future terminal fidelity or throughput requirements actually demand `libghostty-vt`, a genuine two-adapter seam can be introduced inside `swarmoo-vt` without breaking callers of `swarmoo-vt::Terminal`.
