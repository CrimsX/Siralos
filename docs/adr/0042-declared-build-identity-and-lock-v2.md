---
id: ADR-0042
status: accepted
domains: [architecture, product, configuration, reproducibility]
paths:
  - ROADMAP.md
  - crates/siralos-core/src/composition/lock.rs
  - crates/siralos-adapters/src/build_identity.rs
  - crates/siralos-adapters/src/lockfile.rs
  - crates/siralos-adapters/src/module/manifest.rs
  - crates/siralos-cli/src/interactive/modules.rs
  - crates/siralos-cli/src/interactive/profile.rs
supersedes: []
---

# ADR 0042 - Declared Build Identity and Lock Schema Version 2

- Status: accepted (owner-directed, 2026-11-27)
- Date: 2026-11-27
- Related: ADR 0036 section 11 and section 12 (lock semantics and explicit
  mutation), ADR 0040 (declarative module application),
  `docs/research/2026-11-04-overhaul-phases.md` (Phase 3/4 exit conditions),
  ROADMAP section 11 item 4

## Context

Item 4 of the delivery order asks the lock to bind a reproducible package's
inputs and outputs. ADR 0036 section 11 lists the identities the advisory lock
may carry - provider, model, Skill, plugin, domain, profile/schema and context
policy - and none of them is a build recipe. Section 12 forbids normal
execution from silently modifying the lock and requires an explicit
stale/out-of-date report when declaration and lock disagree. The Phase 3/4
planning note adds two constraints: the authority-only advisory lock "cannot
silently become the new build lock", and a format migration with explicit
user-triggered creation is required.

The immediate problem was concrete. The vendored two-root recipe reproduced an
888,410-byte component with SHA-256 `bb0e9c62...`, while the artifact installed
in the tree was 889,818 bytes, `6b8953f6...`, built from the ambient cache. No
installed artifact could be derived from declared inputs, and nothing recorded
which recipe, toolchain, target or source bytes produced what was running.

## Decision

1. A module declaration may carry `[modules.<id>.build]`: a recipe id, the
   toolchain, the target, an ordered list of workspace-relative inputs with
   SHA-256 digests, and one output path and digest. The block is strict and
   bounded; unknown fields, malformed digests, duplicate inputs, an output that
   is also an input, and out-of-bound sizes are refused at load.

2. The lock records `schemaVersion = 2` and a `builds` array whose entries are
   bound **inside** the domain-separated lock digest. The binding is therefore
   transitive: a change to a build field changes the one value a user holds.
   A lock without the marker is version 1; the v1 payload and its digest are
   unchanged, and a v1 file still loads and re-derives against the v1 payload.
   The marker is written on every lock, so "absent" strictly means "written
   before this format".

3. Verification is structural, not a caller's convention. The lock writer
   re-reads and hashes every declared input and the output through the bounded
   complete-read primitive before staging anything, refuses a mismatch with
   `BUILD_INPUT_DRIFT`, `BUILD_OUTPUT_DRIFT` or `BUILD_DECLARATION_INVALID`,
   and writes nothing on refusal. Creation stays the explicit
   `siralos profile lock` operation; execution never writes the lock.

4. The modules view reports the same verdict as an advisory `build:` line
   beside the existing `lock:` line. Neither gate activation or authority.

5. Scope, stated rather than implied: the lock binds modules, the
   effective-policy digest, and declared builds. It does not bind the selected
   Host, stable shared guidance, the desktop layout or the renderer. The build
   check establishes integrity over declared bytes; it is not OS-enforced build
   control, which remains unavailable on Windows by construction.

## Consequences

- A drifted input or output is refused at write time and visible in the modules
  view, instead of being discovered after the fact.
- Existing locks keep working: v1 loads unchanged, and a v1 lock whose
  workspace now declares builds recomputes as v2 and reports stale, which is the
  migration signal the planning note asked for.
- Five differential scenarios pin the new lock construction; no frozen record
  was edited. The corpus now has 314 scenarios under `corpusVersion` 95, so that
  version no longer names a single corpus digest until the coordinated bump
  re-stamps the digest-bound evidence documents.
- Item 4 is only partly satisfied: the Host, guidance, layout and renderer
  bindings and the two-root reconstruction remain open, and Phase 3 and Phase 4
  stay open.

## Alternatives rejected

- **A separate `buildDigest` key outside the lock digest.** No corpus motion,
  but the build block would no longer be bound to the module entry: a
  consistent double-swap would verify as current.
- **A v2-only reader.** Breaks every existing lock; section 12 wants an explicit
  report, not a hard failure on upgrade.
- **Silent upgrade on read.** Forbidden by section 12 and by the Phase 3/4 note.
- **Building the verification into one caller.** Rejected in review: a
  `cfg(windows)` call-site convention leaves the raw writer reachable and the
  invariant untested on the platforms that do not compile the caller.
