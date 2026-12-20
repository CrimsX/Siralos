---
id: ADR-0046
status: accepted
domains: [architecture, security, process]
paths:
  - crates/siralos-adapters/src/self_activate/launch.rs
  - crates/siralos-adapters/src/self_activate/launch_tests.rs
  - crates/siralos-adapters/src/self_activate/pointer_tests.rs
  - crates/siralos-adapters/src/self_activate/effects.rs
  - crates/siralos-adapters/src/self_build/seam.rs
  - crates/siralos-cli/src/launcher/mod.rs
  - crates/siralos-cli/tests/launcher.rs
  - docs/development/SELF_UPDATE.md
  - ROADMAP.md
  - CHANGELOG.md
supersedes: []
---

# ADR 0046 - Automatic Launcher Rollback

- Status: accepted (owner decision, 2026-12-17)
- Date: 2026-12-17
- Related: the launcher-based self-update record of 2026-12-16 in
  [ROADMAP.md](../../ROADMAP.md) and [CHANGELOG.md](../../CHANGELOG.md),
  [SELF_UPDATE.md](../development/SELF_UPDATE.md), the bounded recovery
  rules in [PROJECT_CONTEXT.md](../development/PROJECT_CONTEXT.md)
- Supersedes, in part: the 2026-12-16 launcher invariant that ordinary
  launches never mutate installation state and that rollback is only ever
  explicit. The launcher-based layout, journal schema 1, activation-time
  health checks, explicit `self rollback`, and (at this decision) the legacy
  rename-aside path were unchanged. The owner retired the legacy rename-aside
  path on 2026-12-20; see [SELF_UPDATE.md](../development/SELF_UPDATE.md).

## Context

The stable launcher introduced on 2026-12-16 validates the journal's recorded
`current` image (regular non-link file, exact byte length, matching SHA-256)
and spawns it. When `current` failed validation it validated the recorded
`rollback` image and spawned that instead without changing the journal; only
the explicit `self rollback` command line committed the journal. A non-zero
child exit never triggered a rollback, and the owner accepted the invariant
that ordinary launches never mutate state.

That left one failure mode unrecorded and repeating: when the current image
is missing, corrupt, or cannot be spawned or executed at all, the launcher
could start the rollback image but the journal still recorded the failed
`current` and the same `rollback` slot. Every later launch repeated the
fallback, and an explicit rollback was still required to converge state.

On 2026-12-17 the owner accepted a narrow automatic rollback for launcher-owned
installations, replacing the earlier "never auto-rollback" acceptance. The
trigger is limited to the two cases where the current image cannot be launched
at all; runtime behavior after a successful start never triggers rollback.

## Decision

### 1. Narrow trigger

Automatic rollback triggers only when the current image cannot be launched at
all:

- **(a) launcher validation failure.** The journal's recorded `current`
  image is missing, is not a regular non-link file, has the wrong byte length,
  or has the wrong SHA-256. A transient read or open error may be retried once;
  a digest or byte mismatch is never retried. The rollback image uses the same
  validation and retry rule.
- **(b) OS spawn or exec failure.** The validated current image cannot be
  started by the OS. The launcher makes one immediate retry for a transient
  spawn or exec failure; a permanent failure triggers immediately.

It never triggers because a child exited non-zero (a user quit, provider
failure, cancellation, or denied command), and it uses no time window or crash
counter. There is no launch-time health probe on every launch, no
startup-readiness handshake, and no claim that an image which starts is
healthy. Activation-time candidate health checks and the candidate health
check before an activation journal commit remain unchanged.

### 2. One bounded flow, one journal compare-and-swap

On a trigger the launcher:

1. re-reads the journal and proceeds only if the failed image is still the
   recorded `current` with the observed generation and slot identity
   (generation plus the exact current slot). If another activation or rollback
   already changed the journal, the launcher does not undo that newer state:
   it selects and launches the new state once, or refuses with a typed
   path-free refusal;
2. validates the recorded `rollback` image at its content-addressed path;
3. health-checks that rollback image at its content-addressed path in the
   existing isolated workspace and home under `<state>/self/health/<run-id>/`
   and requires the reported version to match the journal slot, reusing the
   explicit rollback verification;
4. commits exactly one journal compare-and-swap with generation + 1,
   `current = rollback`, and `rollback = null`; there is no pending phase, no
   image rename, no installed-path health check, and no second journal write;
5. writes a path-free notice to stderr and spawns the restored image with the
   original arguments, environment, stdio, and working directory, propagating
   its exit status. The notice is:

   ```text
   siralos: automatic rollback: restored version <v> (sha256 <digest>) because the current image could not be started
   ```

The notice never touches stdout, so headless JSON (`--print --json`) and
other stdout consumers stay clean. Failures use typed path-free codes with
fixed details; they never include raw OS errors, health-probe output, or
paths.

### 3. Shared rollback operation and explicit behavior

The explicit `self rollback` body and automatic rollback are one shared
rollback operation taking an optional expected failed current (generation and
slot). Explicit `self rollback` passes none and keeps its existing launcher
behavior and output unchanged. Automatic rollback passes the observed failed
slot. Journal schema stays 1 with no format change, and no OS lock is added;
the documented cross-process compare-and-swap residual remains.

### 4. Fail-closed cases and no loop

- If the rollback image is missing, fails validation, fails its health check,
  or reports the wrong version, there is no journal change and no spawn; the
  launcher returns a typed path-free refusal, `current` stays recorded, and
  explicit `self rollback` remains available.
- A lost commit race is a typed conflict refusal and is not retried against
  the changed journal (at most one re-read of the journal per launch). A
  journal write failure leaves the old journal and spawns nothing; the failure
  to record the rollback is fail-closed.
- The rollback slot is consumed by the commit, so there is no loop. If the
  restored image fails validation or health there is no commit; if it fails to
  spawn after the commit, the launcher reports a typed refusal and does not
  roll back again.
- A crash before the commit leaves the complete old journal, so the next
  launch retries; a crash after the commit leaves `current = rollback` and
  `rollback = null`, so the next launch spawns the restored image.

### 5. Scope and limits

Automatic rollback applies only to launcher-owned installations with a valid
journal. Plain entries without a journal are unmanaged and are refused with a
typed migration instruction telling the user to run `self install --entry <path>`
once; a missing or invalid journal never falls back to a legacy path.
This refusal replaced the earlier explicit-only legacy rename-aside path by
owner decision 2026-12-20. The trigger deliberately does not cover runtime
failures after a successful start (a non-zero exit, a crash, a provider
failure, or a cancelled turn), does not add a startup-readiness handshake, and
does not add any recovery beyond the one recorded rollback slot.

The launcher process seam keeps `exec` as the normal Unix success path; an
`exec` failure returns and permits rollback, so the slice does not replace
`exec` with a supervising spawn/wait loop.

## Verification

The hermetic tests in `crates/siralos-adapters/src/self_activate/launch_tests.rs`
cover every validation trigger (missing, non-regular/link, wrong length, wrong
digest), the spawn-failure trigger, one retry for transient validation and
spawn errors versus no retry for a digest mismatch, non-zero child exit
propagation without rollback, rollback missing/validation/health/version
failures with no commit and no spawn, concurrent activation superseded or CAS
conflict without undoing newer state, write failure, kill points around the
commit, no-loop rollback spawn failure, generation increment, and path-free
notices. The real-binary tests in `crates/siralos-cli/tests/launcher.rs` use
temporary installations and the Cargo-built test helper (never the
repository's own target binary) and cover clean JSON stdout with the stderr
notice, a validated image that fails to spawn, and killed processes at the
auto-rollback journal points.
