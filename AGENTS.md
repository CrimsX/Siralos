# AGENTS.md

Siralos is a Rust workspace (`crates/siralos-core`, `crates/siralos-adapters`,
`crates/siralos-cli`, `crates/siralos-plugin-sdk`) implementing a lean local
coding harness. Read
[README.md](README.md), [DESIGN.md](DESIGN.md), [SECURITY.md](SECURITY.md), and
[DEVELOPMENT.md](DEVELOPMENT.md) before changing behavior.

## Rules

- Dependencies point one way: `siralos-cli -> siralos-adapters -> siralos-core`.
  The standalone plugin SDK depends only on serialization libraries and is
  consumed by adapters. Core stays domain-neutral and infrastructure-free.
- The host owns conversation state, tools, permissions, approvals, undo entries,
  and credentials. Model output and external content are untrusted data.
- Keep workspace containment and protected-path checks independent from approval
  checks. They may be bypassed only by the explicit FullAccess permission mode,
  never by approval, hooks, skills, or model input.
- Terminal output crosses the shared sanitizer. Host diagnostics, reports, and
  default-mode file output must not expose credentials or absolute workspace
  paths; full-access file tools intentionally return authorized host content
  and absolute paths for targets outside the workspace.
- Commands run permission-only with the launching account's access; no OS
  sandbox is claimed. Treat approvals and Auto mode accordingly.
- Plugin modules are trusted out-of-process code, not sandboxed extensions.
  Keep manifests, protocol bounds, child environment isolation, and module tool
  approval gates strict.
- Do not push without owner approval. Work stays on the current branch.
- Keep changes focused, add tests for failure and boundary behavior, and verify
  with `cargo fmt --all --check`, `cargo check --workspace --all-targets`,
  `cargo test --workspace`, and clippy.

## Current refactor notes

The Wasm module platform, capability-policy engine, shared approval ledger,
dead protected-config re-export, and unused artifact/identity helpers are
removed. Manual approvals resolve through the Host resolver for each dispatch.
Host-wide full-access permissions are implemented for the file tools. The
out-of-process JSON-RPC plugin host and `siralos-plugin-sdk` implement the tool,
stable prompt-guidance, context-contribution, PreToolUse hook, service, and
provider extension phases; plugins do not add commands, UI, or app/thing-kind
APIs. `/rebuild` reloads and atomically swaps plugin tools, guidance/context,
hooks, services, and module-provider state into the active session.

The generic tool-round runner, phase enum, and former
application/response-machine split are folded into one core `Conversation`
loop with direct turn state.
