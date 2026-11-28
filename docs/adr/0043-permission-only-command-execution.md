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
the product must not claim isolation for them. Slices a1, a2 and b are
implemented: the plan binding, the post-grant recheck, the environment
binding, the killing caps, the approval audit, and the permission-only
backend that runs approved `bash` commands on Windows. The runtime itself is
still present and still gates `bash` on Linux and macOS, so this record
remains the contract the remaining slices must satisfy.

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

Slice (b) is implemented. On Windows the prepared, approved `bash` path runs
through the permission-only backend, while the legacy direct (unapproved) path
still returns its typed refusal and the host rule for `process.execute`
remains `Ask`. The post-grant recheck still runs before every launch. On Linux
and macOS the Sandbox Runtime still gates `bash` behind its live canary, and a
configuration where it cannot prove enforcement still takes the host refusal.
The runtime, its provisioning and its evidence remain until phase (c); the
corpus subjects were not amended by slice (b) because the harness builds the
tools directly rather than through session selection. No document may claim
that an approved command is isolated, and no document may claim that it is
unconstrained either: on Windows it is permission-only, with the launching
account's access and no filesystem, network, or process-tree isolation.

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
