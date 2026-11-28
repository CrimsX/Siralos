---
title: "Approval Is the Authority: Permission-Only Execution and the Retirement of the Sandbox Runtime"
label: "wayfinder:decision"
status: "accepted"
date: "2026-11-27"
supersedes: []
---

# 183 — Approval Is the Authority: Permission-Only Execution and the Retirement of the Sandbox Runtime

Map · [ADR 0038](../../adr/0038-default-mutable-execution-tools.md) · [ADR 0004](../../adr/0004-sandbox-and-permission-boundary.md) · [ADR 0007](../../adr/0007-sandboxed-validation-command-runners.md) · [harness simplification audit](../../research/2026-11-03-harness-simplification-audit.md) · [182](182-time-window-feed-module.md)

## 1. The report

Owner-directed, 2026-11-27. The delivery order's fifth item asks for a child
that builds, tests and launches a candidate module while the parent keeps the
conversation. That child needs process execution, and process execution is
gated today on the Anthropic Sandbox Runtime: `bash` runs only where the
backend's live canary proves enforcement, which is nowhere on Windows by
construction. The owner asked whether the plan had been to remove that runtime
and use the permission model instead, then directed it: **use only the
permission-only model, retire the sandbox runtime, and remove it.**

The audit turned up by that question lists the option and its price. Its own
beside-the-point is the one that matters here: under a permission-only model,
approved programs run with the launching account's OS access, and the product
must stop claiming isolation for them. The owner accepted that trade. This
record fixes the boundary; the implementation contract lands in the ADR that
follows it.

## 2. The rule

- **Approval is the authority, not a confirmation in front of one.** One
  approval authorizes one exact invocation: the command's bytes, the
  host-resolved shell program and argv, the working directory, the environment
  policy and the limits, digested together and bound to the task revision. Any
  change to any seam element re-prompts. The granted value is executed from the
  owned prepared form, so the argv that runs is the argv that was approved.
- **Default deny.** `process.execute` is denied unless a profile carries an
  explicit ask; there is no public spelling that grants command execution
  outright, and no session-wide or pattern-based pre-approval. Unmatched
  capability stays deny.
- **What still holds.** Harness-mediated file tools keep containment, protected
  paths, checkpointing and per-action approval. Commands keep bounded output,
  timeout, cancellation and the environment allowlist. The terminal sanitizer
  remains the single output boundary.
- **What stops being claimed.** Filesystem isolation and network denial for
  child processes. Process-tree confinement, until a later decision chooses a
  platform mechanism. Controlled `HOME`/`TEMP`: with no private run directory,
  they pass through, and the document says so rather than implying otherwise.
- **Approval authorizes a process, not a repository state.** The program then
  reads `build.rs`, package scripts, git hooks and anything it downloads; none
  of that is re-validated after launch. The ADR must say this in one sentence.

## 3. What dies with it

- The pinned runtime: the backend, probe, canary, per-execution settings and
  version gate in `siralos-adapters`, the CI installs in both platform jobs, and
  the `SIRALOS_PROVE_SRT` live rows.
- The Phase 2b offline wasm build proof, which runs only under that runtime.
  It is withdrawn with a dated record; it is not deleted quietly.
- `sandbox.backend` in the trusted configuration and its schema branch, the
  readiness items that report isolation, and the harness's frozen `/sandbox`
  transcript vocabulary.
- Roughly thirty claim sites across SECURITY, AGENTS, ARCHITECTURE, README,
  ROADMAP, three ADRs and this map. ADR 0004 is superseded in part; 0007 and
  0038 keep their runner and approval shapes and lose the sandbox substance.

## 4. What we accept

- An approved command can read the account's credentials and reach the network.
  The repository's own build scripts run with the same access once a command
  that uses them is approved. The control is the prompt and its binding, and its
  wording must say so.
- Windows gains a command surface it did not have. Linux and macOS lose the only
  confined build evidence this repository ever produced.
- The first slice guarantees killing the shell child, not its descendants. A
  job object or process group is a later decision with its own evidence.

## 5. Why not the alternatives

- **Structured runners only.** Deletes the general tool the owner asked to
  enable, and does not constrain anything a shell already launches.
- **Container isolation.** A heavier story with no Windows path in this scope,
  and the delivery order is already paying for one build story.
- **Treat an approved repository as trusted.** Approval binds one invocation at
  one instant; the repository can change afterwards, which is precisely why the
  binding is per call.

## 6. Follow-through

Five phases, each with its own evidence: the command permission model and
approval binding; enabling the shell on Windows under it; deleting the runtime
and its provisioning; amending the five corpus subjects with candidate-authored
records; and rewriting the claims. The ADR follows this record and carries the
verbatim statement of what approval does and does not mean.
