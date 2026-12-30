# Development

Requirements: a current Rust toolchain (see `rust-toolchain.toml`) and Node.js
only for the optional dependency-free repository hygiene scripts.

## Build and check

```powershell
cargo fmt --all --check
cargo check --workspace --all-targets
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
cargo test --workspace --all-targets --all-features --locked
```

Useful CLI commands:

```powershell
cargo run --bin siralos -- --help
cargo run --bin siralos -- --print "hello"
cargo run --bin siralos -- --auto --read src --write src/lib.rs --print "hello"
cargo run --bin siralos -- --full-access --print "hello"
cargo run --bin siralos -- --enable-plugin <name> --print "hello"
cargo build -p siralos-plugin-sdk --bin siralos-plugin-echo
```

Optional Node checks:

```powershell
npm run check:docs
npm run check:secrets
```

## Layout

- `crates/siralos-core` — host loop, approvals, permissions, projection,
  provider events, workspace path contract.
- `crates/siralos-adapters` — filesystem tools, undo store, command runner,
  providers, config/hooks, threads, audit log, plugin host.
- `crates/siralos-plugin-sdk` — standalone plugin-facing JSON-RPC protocol
  for tools, prompt guidance, context contributions, PreToolUse hooks,
  services, and plugin providers, serve loop, and reference echo executable.
- `crates/siralos-plugin-mcp` — trusted plugin executable bridging bounded
  stdio MCP servers into the normal plugin tool phase; not part of core.
- `crates/siralos-cli` — TUI, headless mode, worker bridge, commands, session
  composition, and tests.

Keep core free of adapters and infrastructure. Keep authority in the host and
present only detached display data across the worker boundary. Add tests for
new gates, state changes, and failure paths.

## State and configuration used by tests

Tests use temporary workspace/config/state directories; do not read the
developer's real `~/.siralos` configuration. The CLI test helper binary is built
by Cargo for integration tests. The plugin process test uses the test-only
`plugin-test-fixture` feature binary and runs under `--all-features`; it copies
the built fixture into temporary global and local plugin folders.

See [README.md](README.md), [DESIGN.md](DESIGN.md), and
[SECURITY.md](SECURITY.md).
