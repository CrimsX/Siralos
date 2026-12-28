# AGENTS.md

Siralos is a Rust workspace (`crates/siralos-core`, `crates/siralos-adapters`,
`crates/siralos-cli`) implementing a lean local coding harness. Read
[README.md](README.md), [DESIGN.md](DESIGN.md), [SECURITY.md](SECURITY.md), and
[DEVELOPMENT.md](DEVELOPMENT.md) before changing behavior.

## Rules

- Dependencies point one way: `siralos-cli -> siralos-adapters -> siralos-core`.
  Core stays domain-neutral and infrastructure-free.
- The host owns conversation state, tools, permissions, approvals, undo entries,
  and credentials. Model output and external content are untrusted data.
- Keep workspace containment and protected-path checks independent from approval
  and permission checks. Never weaken a gate with a pathname recheck hidden in
  an adapter.
- Terminal output crosses the shared sanitizer. Never expose credentials or
  absolute workspace paths in model-facing or report-safe output.
- Commands run permission-only with the launching account's access; no OS
  sandbox is claimed. Treat approvals and Auto mode accordingly.
- Do not push without owner approval. Work stays on the current branch.
- Keep changes focused, add tests for failure and boundary behavior, and verify
  with `cargo fmt --all --check`, `cargo check --workspace --all-targets`,
  `cargo test --workspace`, and clippy.

## Current refactor notes

The Wasm module platform is removed. Full-access host-wide permissions and the
out-of-process JSON-RPC plugin host are approved targets that are not yet
implemented; selecting full-access currently refuses.
