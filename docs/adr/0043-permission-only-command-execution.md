---
id: ADR-0043
status: accepted
domains: [security, architecture, process]
paths:
  - ROADMAP.md
  - SECURITY.md
  - crates/siralos-core/src/runtime/command.rs
  - crates/siralos-core/src/tool/audit.rs
  - crates/siralos-core/src/tool/approval.rs
  - crates/siralos-core/src/tool/session.rs
  - crates/siralos-adapters/src/process/env_source.rs
  - crates/siralos-adapters/src/process/output_cap.rs
  - crates/siralos-adapters/src/process/permission_backend.rs
  - crates/siralos-adapters/src/process/shell.rs
  - crates/siralos-adapters/src/tool/approval_audit.rs
  - crates/siralos-adapters/src/tool/bash_tool.rs
  - crates/siralos-cli/src/interactive/session.rs
supersedes: [ADR-0004]
---

# ADR 0043 - Permission-Only Command Execution

- Status: accepted (owner-directed, 2026-11-27)
- Date: 2026-11-27
- Related: decision 183
  ([183-permission-only-execution](../wayfinder/decisions/183-permission-only-execution.md)),
  ADR 0007 (runner shape), ADR 0038 (default tools and approval bindings)
- Supersedes: ADR 0004. Its capability model, permission evaluator and
  adapter boundary survive and are restated below; its choice of the Sandbox
  Runtime as the first backend, its live-conformance gate and its
  fail-closed-on-unavailable rule are retired.

## Context

Siralos gated command execution on an OS sandbox: the Anthropic Sandbox
Runtime, pinned at 0.0.70, whose live canary had to prove filesystem grants,
a host-read allowlist, network denial and tree confinement before `bash` would
run at all. On Windows that canary cannot pass by construction, so the tool
refused on the only platform the project ships to.

The owner directed the alternative that the harness-simplification audit had
already described: permission-only execution. Its price is the audit's own
sentence - approved programs run with the launching account's OS access, and
the product must not claim isolation for them. Slices a1, a2, b and c are
implemented: the plan binding, the post-grant recheck, the environment
binding, the killing caps, the approval audit, the permission-only backend, and
the deletion of the enforcing backend, its pinned runtime, its provisioning and
its live rows. The permission-only backend is now selected on every platform,
and the corpus amendment that re-authors the three superseded records is slice
(d), recorded in §6.

## Decision

### 1. Approval binds one exact invocation

A command approval names exactly what will run. The Host prepares a
`CommandPlan` - the command bytes, the resolved shell program and argv, the
canonical working directory, the resolved environment (names and values), and
the execution limits - renders it as a length-prefixed binding, and folds that
binding into the one-time approval digest together with the task revision.
Length prefixes keep the binding unambiguous: no element can impersonate
another, and two argv splits of the same characters digest differently.

### 2. The approved value is the executed value

The prepared action owns the plan. After the grant, the gate calls the
action's recheck, which re-runs the same shell resolution and the same
environment construction and refuses on any change; execution consumes the
plan and re-derives nothing. A `PATH` swap, an environment change, a different
command or a bumped revision therefore denies instead of running something the
user did not approve. The recheck is a refusal, not a re-resolution.

### 3. Bounds are enforced, not advisory

The output caps kill: the supervisor reads one byte past a cap, terminates and
reaps the child, and forces the exit code to absent, so a truncated stream can
never present as success. Timeouts and cancellation use the same supervisor.
The environment is passed exactly as bound and names outside the allowlist are
refused before the spawn.

### 4. Every decision is audited

One closed record per prepared approval decision and terminal status: tool,
plan digest, approval digest, task revision, verdict (approved, denied,
recheck-denied, cancelled) and outcome. Records are appended under the trusted
state directory, size-bounded, with no environment value, credential or
absolute path. A write failure marks the result and lands in the failure
ledger rather than being dropped.

**Audit scope.** The audit covers command-plan approvals. The older
`write`/`edit` approval path uses the legacy action digest and has no command
plan; it is not covered by these records, and a later reader should not expect
it to be.

### 5. What approval means, verbatim

> An approved command runs as the launching account, with that account's
> filesystem and network access. Approval binds one exact invocation -
> program, arguments, working directory, environment, limits - and authorizes
> it once. Approval is not containment: Siralos does not and cannot constrain
> what an approved program does, and whitelisting a shell executable
> constrains nothing, because the shell receives the model's command as one
> argv word. Only Harness-mediated file tools keep containment, protected-path,
> checkpoint and approval checks; those checks do not extend to child
> processes, repository build scripts, or anything they execute.
>
> Approval authorizes a process, not a repository state. The program then
> reads build scripts, package scripts, hooks and anything it downloads, and
> none of that is re-validated after launch.

### 6. What has changed and what has not

**Slice (c) landed (2026-11-28).** The Anthropic Sandbox Runtime is deleted: the
enforcing backend module (`mod`, resolution, settings, run, canary, tests), its
declaration and exports, the pinned distribution and version (`0.0.70`), the
`srt` binary name, the `SRT_DEBUG` handling, the settings builder, the version
reader, the `PATH` resolver and the `SIRALOS_PROVE_SRT` live rows are gone,
along with the CI provisioning in both platform jobs and the `phase2b_live`
workflow input. The Phase 2b offline wasm build proof is withdrawn with a dated
record, not deleted quietly. Selection collapses: **every platform** now selects
the permission-only backend, so it is the only executing path in production.
`SandboxAvailability::Available` and `SandboxEnforcement` survive, unused by
any product backend, because the differential harness constructs the scripted
backend directly and pins the runner mapping through it; the permission-only and
unavailable states are what the product reports. The host refusal
(`HostSandboxBackend`) also survives: `BashTool::new` still constructs it, and
the corpus pins that typed `sandbox_unavailable` refusal byte-exactly. The
trusted configuration lost its `sandbox.backend` key and schema branch, and the
harness's frozen `/sandbox` transcript entry is removed.

**What remains for slice (d) — the corpus amendment.** Three pinned scenarios
still record the deleted vocabulary, and slice (c) could not touch them: the
corpus and its evidence must stay byte-identical. Measured on this working tree
by running the harness per scenario and comparing against the assembled
reference set (frozen oracle minus supersessions, plus the post-freeze
expectations and the supersession replacements), **306 of 309 required
applicable scenarios match**. The three deviations and their exact shape:

- `user-config-matrix`: `config.sandbox.backend` is absent in five cases
  ("auto" four times, "anthropic-runtime" once).
- `command-catalog-snapshot`: 51 entries become 50, the entries after
  `/tools` shift, and the catalog revision digest changes.
- `cli-session-set`: `catalogParse` 51 → 50, the frozen help text loses the
  `/sandbox` line, and the `system-commands-unavailable` case drops from ten
  writes to nine because `/sandbox` now renders "Unknown command".

Slice (d) must therefore amend **two** things, not one. First, the three
candidate-authored supersession records in
`tests/differential/evidence/post-freeze/supersessions.json`. Second — and this
is the part that cannot be deferred to a record edit — the shared protocol
validator `tests/differential/shared/protocol/provider-config.mjs`, which
asserts that a user-config record's `sandbox` object has exactly the keys
`["profile", "backend"]` and that `backend` is one of `auto` /
`anthropic-runtime`. While it still demands the removed key,
`npm run check:differential` would stop at protocol validation with exit 2 (a
harness error) rather than exit 1 (a deviation), because the validator checks
the candidate record before the comparison runs. A reviewed amendment that the
harness builder runs on a host where process spawning works must re-author the
records, narrow that validator, and re-run the pinned differential to a printed
audit. One further record is pinned but **does not deviate**: `default-tools.bash-unavailable`
carries the direct-path refusal text, which still reads "No enforcing backend is
pinned in this repository (ADR 0038 §2)". That sentence is true again — no
enforcing backend is pinned — so the record needs no amendment; a wording pass
that retires the ADR 0038 cross-reference belongs with slice (d) if it is ever
taken. No frozen record was edited by slice (c).

Earlier slices: (b) made the prepared, approved `bash` path run through the
permission-only backend on Windows while the legacy direct (unapproved) path
keeps its typed refusal and the host rule for `process.execute` remains `Ask`;
the post-grant recheck still runs before every launch.

No document may claim that an approved command is isolated, and no document may
claim that it is unconstrained either: on every platform it is permission-only,
with the launching account's filesystem and network access and no filesystem,
network, or process-tree isolation.

## Consequences

- The approval prompt becomes the security control, so its content is the
  boundary: command, resolved program, argv policy, working directory,
  environment names and limits, each visible before the grant.
- Windows gains a command surface it never had, and Linux and macOS lose the
  only confined build evidence the repository produced. That evidence is
  withdrawn with a dated record when the runtime is deleted, not quietly
  deleted.
- The first slice guarantees killing the shell child, not its descendants. A
  job object or a process group is a later decision with its own evidence.
- Credential isolation inside the Host process is unchanged; what changes is
  that a child process inherits the account's reach regardless of it.

## Alternatives rejected

- **Keep the runtime and refuse on Windows.** Leaves the delivery order's
  fourth item unbuildable on the shipping platform, and the owner rejected it.
- **Structured runners only.** Deletes the general shell the owner asked to
  enable and does not constrain anything a shell already launches.
- **Container isolation.** A larger story with no Windows path in this scope.
- **Treat an approved repository as trusted.** Approval binds one invocation at
  one instant; the repository can change afterwards, which is why the binding
  is per call.
