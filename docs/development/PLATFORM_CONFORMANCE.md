# Siralos platform conformance

Status: authoritative (pre-Stage-4 assurance, contract Part 9 / Part 10).

## Supported Tier-1 matrix

A platform is supported only when Siralos executes real tests there.
The Tier-1 matrix is:

| OS      | CI runner      | Build                       | Tests                | Differential harness | CLI                   |
| ------- | -------------- | --------------------------- | -------------------- | -------------------- | --------------------- |
| Linux   | ubuntu-latest  | `cargo check/test --locked` | full workspace suite | POSIX scenarios      | `--version`, `--help` |
| Windows | windows-latest | `cargo check/test --locked` | full workspace suite | Windows scenarios    | `--version`, `--help` |
| macOS   | macos-latest   | `cargo check/test --locked` | full workspace suite | POSIX scenarios      | `--version`, `--help` |

`.github/workflows/rust.yml` enforces the matrix; `fail-fast: false`
keeps every platform's evidence visible. The Linux gate additionally
runs fmt, clippy, documentation, differential, ratchets, the supply
chain gate, and the core-only check. Every Tier-1 runner executes the
default-feature `siralos` binary for both identity and help behavior.

Local hosts resolve the toolchain the same way CI does: `rust-toolchain.toml`
pins the channel only, so every platform uses that channel's default host —
`x86_64-pc-windows-msvc` on Windows, which is what `rustup show
active-toolchain` reports here — and the CI Windows runner installs no target
either, so it resolves to the same host. This file previously recorded Windows
local development as using the GNU host target with MinGW-w64. **Nothing
implements that**: no `--target x86_64-pc-windows-gnu` is passed anywhere in the
repository, the toolchain file carries no `targets` entry and no host override,
and no `.cargo/config.toml` exists. It is unimplemented direction rather than
current behaviour, and adopting it needs its own decision; today the MSVC host is
what runs, and linking therefore needs the MSVC build tools and the Windows SDK.

## Platform-sensitive Stage 1–3 behavior

Covered today by tests and the differential harness: path separators,
Unicode and non-UTF-8 paths, environment propagation, state-dir
resolution (USERPROFILE/HOME semantics per platform), CLI exit codes,
stdout/stderr separation, and probe subprocesses with scrubbed
environments.

Platform-sensitive effects are covered where the live surface exercises them.
`write`/`edit` exercise atomic writers, quarantine/rename semantics, and
containment/symlink refusal, with a checkpoint created first; platform-specific
permission and read-only failures are covered where the CI matrix runs them.
`bash` exercises cancellation and direct-child cleanup under the permission-only
backend (no process-tree guarantee). File deletion remains unavailable (D5), so
delete-by-tool semantics are still untestable.

What carries platform conformance today: the read surfaces (canonical root,
containment-safe resolution, bounded exact reads, deterministic list/search), the
differential harness, the `write`/`edit` mutation and checkpoint path, the
approved `bash` path, and the atomic writers for the trusted provider
configuration, lock, and replay store. Policy will represent semantic platform
differences explicitly rather than normalizing them away.

## Path correctness (contract Part 10)

The Rust candidate keeps filesystem identity in `Path`/`PathBuf`/
`OsStr`/`OsString` exclusively; there is no lossy UTF-8 conversion in
authoritative identity, equality, authorization, revision binding, or
mutation targeting. The only `display()` conversions are the
differential probe protocol output and CLI usage text — both are
diagnostics/presentation, never authoritative identity (documented in
`crates/siralos-adapters/src/paths.rs` and the harness).

Regression tests: non-UTF-8 home paths (Windows wide and Unix byte
variants), Unicode home paths, and the canonical `.siralos` name.
