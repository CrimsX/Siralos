# Synthetic conformance domain (Stage 3R R6)

This directory holds the deterministic synthetic Domain that proves the
production Host/Domain boundary (ADR 0034). It is test/conformance
material only: it is NOT a shipped product Domain, and it contains no
product-specific semantics.

## Layout

- `guest/` — standalone Cargo crate building the conformance component
  (`siralos-domain-conformance-guest`) for `wasm32-wasip2` against the
  production WIT (`crates/siralos-adapters/wit/module-abi.wit`). The
  guest exports `domain-api` (bind, query, request-effect) and imports
  `host-effects`; its `query` accepts deterministic markers:
  `trap` (guest fault), `loop` (unbounded execution), `denied`
  (guest-initiated denied effect), and any other text (deterministic
  semantic query: token count and byte length). Its `bind` accepts
  deterministic provisional-effect markers: `effect-bind` (performs a
  permitted workspace read during bind and succeeds only when the
  provisional mediator grants it), `exec-bind` (requests an
  out-of-grant process-exec during bind and rejects when denied), plus
  the failure markers `reject-bind`, `trap-bind`, and `loop-bind`.
- `guest-incompatible/` — fixture guest built against a 1.1.0 WIT with
  an added interface member; the production 1.0.0 host must refuse to
  instantiate it (unknown/incompatible ABI fails explicitly).
- `fixtures/` — the exact checked-in component bytes consumed by the
  production conformance tests
  (`crates/siralos-adapters/tests/domain_conformance.rs`), which assert
  their exact SHA-256 digests.

## Rebuilding the components

Prerequisites: the pinned Rust toolchain with the `wasm32-wasip2`
target, `wasm-tools`, and `wit-bindgen` availability as documented in
the assurance workflow. Rebuild and refresh the fixtures with:

```text
npm run build:domain-conformance
```

or manually:

```text
cargo build --manifest-path tests/domain-conformance/guest/Cargo.toml
  --release --target wasm32-wasip2 --locked
cp tests/domain-conformance/guest/target/wasm32-wasip2/release/\
  siralos_domain_conformance_guest.wasm \
  tests/domain-conformance/fixtures/conformance-module.component.wasm

cargo build --manifest-path tests/domain-conformance/guest-incompatible/Cargo.toml
  --release --target wasm32-wasip2 --locked
cp tests/domain-conformance/guest-incompatible/target/wasm32-wasip2/release/\
  siralos_domain_conformance_guest_incompatible.wasm \
  tests/domain-conformance/fixtures/incompatible-module.component.wasm
```

The build script prints the new SHA-256 digests; when the bytes change,
update the digest constants in the conformance test file in the same
change. The standalone guest lockfiles are not audited by the scheduled
`cargo-deny` job, which covers only the three retained experiment
lockfiles; do not assume they inherit the dependency policy from the
product workspace.

## Phase 2b controlled build proof (WITHDRAWN 2026-11-28)

> **Withdrawn 2026-11-28 (ADR 0043 slice (c), decision 183 §3).** This proof is
> no longer offered, and no part of it is claimed. It was recorded here as a
> developer-only, Linux x86-64-only, `#[ignore]`d test
> (`live_phase_2b_linux_build_proof`) that built this guest for
> `wasm32-wasip2` offline under the pinned Anthropic Sandbox Runtime, selected
> with `SIRALOS_PROVE_SRT=1` and `srt@0.0.70` on `PATH`. The runtime, the
> backend module that hosted the test, its CI steps and the
> `workflow_dispatch` `phase2b_live` input are deleted. It was never executed
> on a Linux x86-64 runner from this working tree, so its live result was always
> `unknown`; withdrawal does not convert that into a pass or a failure. The
> record is kept so the absence is explicable: the offline-build containment it
> would have demonstrated was a property of the deleted runtime, and no
> replacement isolation is claimed. The product build route remains unavailable
> for its own reasons, recorded in [SECURITY.md](../../SECURITY.md). The plugin
> API and package format remain Phase 3 work.

What the withdrawn test did, for a future reader: it staged the guest source,
`Cargo.lock`, and production WIT; vendored the locked dependencies before the
sandbox with the pinned cargo; gave the supervisor disjoint read-only input and
writable output roots plus a fixed Host-supplied Cargo environment; and ran
`cargo build --locked --offline --release --target wasm32-wasip2 --manifest-path
repo/tests/domain-conformance/guest/Cargo.toml`. It would have proved a fresh
artifact in the output root, an unchanged input digest, a denied write to a
disposable input, a denied read of an undeclared fixture file, and a denied
direct TCP connect. Any future version of this proof needs a new decision and a
new confinement mechanism, not the deleted runtime.

## What the conformance tests prove

`cargo test -p siralos-adapters --test domain_conformance` proves, on
the real production boundary: exact-byte digest identity, load only
when ABI-compatible (versioned export name checked before
instantiation), wrong/stale digest rejection before any semantic work,
deterministic semantic queries, the permitted mediated workspace read
and the denied process-exec request (grant-checked, bounded), the
absence of any ambient filesystem/network/process import (only the
world interfaces plus the minimal wasm32-wasip2 std plumbing), trap
containment with typed fault outcomes and session stop, fuel-bounded
termination of pathological guests, input/output/host-call bounds,
cancellation, and session-scoped activation binding.

## Resource bounds and typed failure classification

The host enforces fuel per call (execution/work budget), input and
aggregate output byte bounds, the Host-call budget, and the store
instance limit. Traps are classified into typed resource failures:
fuel exhaustion is `ResourceExceeded(Fuel)`, memory-limit traps are
`ResourceExceeded(Memory)`, aggregate output over the semantic result
bound is `ResourceExceeded(OutputBytes)`, and Host-call exhaustion is
`ResourceExceeded(HostCalls)` (Host-observed; the guest protocol only
carries a bounded disposition). Observed on the retained Wasmtime
47.0.3 line: the sync store-limiter `memory_size` cap does not engage
for component-model guest linear memory growth, so memory containment
rests on the fuel/work budget plus the typed classification; the
store-limiter `instances` cap is enforced. This observation is part of
the compatibility evidence for any future Wasmtime bump.
