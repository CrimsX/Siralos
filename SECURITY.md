# Siralos security

This document describes the Siralos security model: how provider-driven capabilities are gated, what an approved process is (and is not) confined by, and what is deliberately not implemented yet.

## Reporting a vulnerability

Do not disclose vulnerability details, credentials, private paths, or exploit
material in a public issue. Use GitHub's private vulnerability-reporting form:

<https://github.com/CrimsX/Siralos/security/advisories/new>

If GitHub does not offer the private form, do not publish the report. A public
issue may state only that the private reporting mechanism is unavailable and
request that it be enabled; it must contain no vulnerability details. Siralos
does not publish or invent a personal security email address.

## Threat model

Siralos will eventually run development commands, tests, formatters, package managers, Git, and Godot processes on the user's machine. Those operations may execute untrusted repository code. The threat model assumes:

- The **repository being developed is untrusted** — its scripts and build steps may attempt to read, write, or exfiltrate anything the harness can reach.
- The **model provider is untrusted** — it may request arbitrary capabilities; every request is gated and enforced.
- The **user is trusted** but may misconfigure Siralos; defaults are conservative.
- The **host machine outside the configured workspace is sensitive** — credentials, SSH keys, browser profiles, and user documents must not be reachable from sandboxed processes.

The current implementation provides provider-accessible read-only inspection, workspace mutation through the default `write`/`edit` tools (per-action approval with auto-checkpoint; file deletion stays unavailable by D5 while the legacy `workspace.create_file`/`workspace.edit_file`/`workspace.delete_file` tools still fail closed as `unavailable` before any write, approval, or checkpoint — the frozen oracle deliberately pins that legacy surface unavailable; checkpoint undo is offered as the user `/undo` family), the approval-gated command surface (no `node-script`/`npm-script` runner can execute — both fail closed as unavailable — while the `bash` default tool runs the exact approved invocation: on Linux and macOS under the pinned Sandbox Runtime where its live canary passes, with typed `sandbox_unavailable` wherever that enforcement is unproven; on Windows under the permission-only backend, where the approved command runs with the launching account's filesystem and network access and no filesystem, network, or process-tree isolation is claimed), sandboxed read-only Git inspection (unavailable at this stage: the adapter requires Siralos-owned private run directories, whose creation and cleanup remain closed by the same ported-parity decision until a reviewed amendment proves parent-bound creation and delete-by-handle cleanup; no corpus scenario pins that primitive directly, and the frozen records pin the typed `unavailable` the Git inspection surface reports), and unknown-command honesty for `/godot-*` input (no Godot runner exists in this repository to dispatch to); the security boundary described here governs all of them.

## Sandbox versus approvals

A permission decision determines whether Siralos permits an operation to proceed. An execution backend determines the technical restrictions under which it runs. On Linux and macOS, approval runs the command under the pinned `validation-offline` sandbox profile after its live canary passes; approval can never make command execution workspace-writable, and typed `sandbox_unavailable` is reported wherever that enforcement is unproven. On Windows the backend is **permission-only**: the approved command runs with the launching account's filesystem and network access, and Siralos claims no filesystem, network, or process-tree isolation for it. Approval there is the authority, not containment: it binds one exact invocation — program, arguments, working directory, environment, and limits — and authorizes it once. The `node-script`/`npm-script` runners fail closed as unavailable on every platform.

## Fail closed

**Why these capabilities are closed (read this before citing a language limit).**

The reason is a **ported-parity decision**, not a limitation of any implementation
language. The Rust implementation was ported to byte-match a frozen TypeScript
oracle that also lacked an identity-bound commit primitive, and the differential
corpus **pins that outcome**:
`tests/differential/corpus/workspace-apply.apply-unavailable.json` and
`tests/differential/corpus/workspace-prepare.unavailable.json` are among the
scenarios asserting a typed `unavailable`. Reopening any of these surfaces is
therefore a deliberate, reviewed oracle amendment — never a code change alone.
An earlier version of this document attributed the posture to the removed
TypeScript runtime; that attribution was obsolete and has been corrected.

When an enforcing backend cannot enforce the requested policy, the process does not run under it:

- No silent host-process fallback inside an enforcing backend.
- No weakened profile.
- No network enablement.
- No fallback to an unrestricted backend.
- An actionable capability error is returned instead.

The executing backend reports its honest state. A backend that cannot express the required enforcement, or whose live conformance probe does not pass, reports `unavailable` with its typed reason (`setup-required`, `dependency-missing`, `unsupported`, or a failed probe); none of those states is treated as secure and none spawns. A backend that can run an approved invocation without OS isolation reports the separate permission-only state (Windows, ADR 0043), including in the approval preview, and never presents itself as enforcement.

## Bounded recovery

Recovery uses existing authority; recovery never creates authority. Any
automatic recovery is bounded, observable, and followed by verification;
verification failure or budget exhaustion stops recovery and reports the
unresolved failure with retained evidence. Recovery never converts
CapabilityDenied into a grant, modifies Permission/Capability policy, disables
protected-path checks, bypasses approval, checkpoint, exact revision/digest,
or sandbox gates, turns `unavailable` into an unsafe fallback, treats model
confidence as Host verification, promotes uncertain state to accepted state,
or silently changes Frozen state. If recovery needs authority not already
granted, it stops and reports the requirement for a new explicit user
decision.

## Provider network separation

The model-provider adapter may contact its configured API endpoint from the Siralos host process. On Linux and macOS, sandboxed child processes never inherit that permission: all built-in enforcing profiles deny outbound network access (`network.outbound: deny`), and there is no networked profile. On Windows the permission-only backend provides no network isolation: an approved command holds the launching account's network access, and both the availability report and the approval preview say so. Selecting any provider must never grant an enforcing child process network access.

## Credential isolation

In the live Rust implementation, provider credentials may be declared as either an `env:NAME` reference or a literal `key:VALUE` in the workspace profile (`HostCredential::from_credential_str`). The resolved secret bytes are retained by the live provider for its provider/session lifetime, not released after one call; `Debug`/`Display` are redacted, the type is never serialized, and diagnostics never echo the value. A profile containing a credential, endpoint, replay/record-replay flag, or context-system opt-in is applied only when the trusted user configuration contains the canonical `[profile]` approval digest (`profileApproval`); `/reload` re-reads that trusted configuration before accepting a changed dangerous profile. The digest covers the parsed authority-bearing profile semantics and deliberately excludes `[modules.<id>]` declarations, so adding or removing a module does not invalidate an approved profile. The legacy exact-file SHA-256 remains accepted while the workspace bytes are unchanged. `siralos --profile-digest <dir>` computes the canonical digest read-only; it composes no session and mutates nothing. Provider HTTP adapters use TLS (`reqwest` + rustls) with bounded (1 MiB), control-character-sanitized response handling, and credentials are sent only as the endpoint's auth header.

Provider credentials and Siralos internal secrets stay in the provider adapter or host process. They must never be:

- added to child environments,
- written into sandbox configuration,
- included in command arguments,
- added to logs or application events,
- exposed through `/sandbox`, `/permissions`, or the sandbox doctor,
- sent to future tools,
- available to project scripts, Godot, or delegated agents.

Child environments are constructed from an explicit allowlist; `process.env` is never forwarded verbatim. The approved `bash` path builds the plan's environment this way and the launch passes exactly that list; the `node-script`/`npm-script` runners remain typed `unavailable` (fail-closed). Variables matching `*_API_KEY`, `*_TOKEN`, `*_SECRET`, `*_PASSWORD`, `AWS_*`, `AZURE_*`, `GOOGLE_*`, `GITHUB_TOKEN`, `GH_TOKEN`, `SSH_AUTH_SOCK`, `NPM_TOKEN`, `NODE_AUTH_TOKEN`, `OPENROUTER_API_KEY`, `DEEPSEEK_API_KEY`, `OPENCODE_API_KEY`, `SIRALOS_CONFIG`, `NODE_OPTIONS`, `BASH_ENV`, `ENV`, `CDPATH`, `GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_CONFIG*`, `NPM_CONFIG_USERCONFIG`, `NPM_CONFIG_SCRIPT_SHELL`, proxy variables (`HTTP_PROXY`, `HTTPS_PROXY`, `ALL_PROXY`, `NO_PROXY`), Godot editor-path overrides (`GODOT_EDITOR_PATH`, `GODOT4_EDITOR_PATH`), and dynamic-library/executable-loading injection variables (`LD_PRELOAD`, `LD_LIBRARY_PATH`, `DYLD_*`) are denied, case-insensitively (Windows environment names are case-insensitive). `HOME`/`USERPROFILE` and `TEMP`/`TMP`/`TMPDIR` pass through from the parent unchanged: decision 183 removed the private run directory, so no Siralos-controlled replacement exists today. Where the Sandbox Runtime wrapper runs, its runtime-required environment is merged under the same deny patterns, and Siralos-controlled values always win. Command environments additionally fix `NO_COLOR=1`, `FORCE_COLOR=0`, `TERM=dumb`, and `GIT_TERMINAL_PROMPT=0`, and the npm runner adds safe npm configuration (`NPM_CONFIG_IGNORE_SCRIPTS=true` disables pre/post hooks while the explicitly requested script still runs, plus audit/fund/update-notifier/color off) with the npm cache and user configuration pointed at sandbox-private run paths. The architecture check prohibits `process.env` inspection in package source.

## Secret-hygiene publication guardrail

`npm run check:secrets` (`scripts/check-secret-hygiene.mjs`) is a publication guardrail, not a vault audit. It scans tracked files and untracked-but-not-ignored files for credential-shaped values, and resolves the git-ignored subset of candidate paths with one batched `git check-ignore` call, skipping those files — a normal `git add` cannot publish them, so they are out of scope. If git cannot be launched or the workspace is not a repository, the ignored set is empty and every file is scanned exactly as before: the check fails closed, never open. See decisions [143](docs/wayfinder/decisions/143-secret-hygiene-entry-review.md) and [144](docs/wayfinder/decisions/144-secret-hygiene-gitignored-paths.md).

## Built-in profiles

- **`inspect`** (default): workspace read-only, no writes, no process execution, no network. This is the profile under which the read-only workspace tools operate; write and process tools are not sent to the provider.
- **`develop-offline`**: workspace reads allowed, workspace writes require one-time approval, process execution requires one-time approval, network denied, minimal environment, protected metadata paths, timeouts, output limits, cancellation. On Windows the permission-only backend provides no network or filesystem isolation for the approved command, and the approval preview says so.
- **`validation-offline`** (internal, never user-selectable): the effective profile governing provider-accessible command execution under an enforcing backend. Workspace reads allowed, workspace writes denied, sandbox-private home/temp/npm-cache writable, network denied, minimal environment, closed stdin, process-tree confinement required. The active user profile may narrow command execution further, never broaden it. The Windows permission-only backend cannot meet these isolation requirements and does not claim to: it runs the exact approved invocation with the launching account's access, no network denial, and no process-tree guarantee. Notably, `develop-offline` permitting approved file edits does not make command execution workspace-writable.
- **`godot-probe-offline`** (internal, never user-selectable): the effective profile for project-independent engine probes (`--version`, `--help`, `--dump-extension-api`) when probing is available. Sandbox-private home/temp, network denied, minimal environment, closed stdin, confined process tree. The workspace is excluded from readable roots (`excludeWorkspaceRead`) and never writable: probes execute a verified private copy inside a Siralos-private run directory and never access the workspace. No probe runner exists in this repository, so no probe runs under this profile here; the profile string is retained policy vocabulary for the external owner-managed module.

There is no networked, unrestricted, or "full access" profile. No public configuration can set `process.execute` to unconditional `allow` in this milestone; a missing process rule fails closed.

## Why network is denied

On Linux and macOS, no current Siralos operation needs outbound network from a sandboxed process. Provider API access happens in the host process. Denying network by default is the conservative baseline; a future profile that enables network would be a new, explicit, security-reviewed decision. On Windows the permission-only backend cannot deny network access, and it reports that honestly instead of claiming isolation.

## Why project configuration cannot broaden access

Sandbox configuration is user-level only (`~/.siralos/config.json`). An untrusted repository must not be able to enable network access, add writable roots, select full access, disable environment filtering, change the backend, or disable protected paths. Project-specific restrictions may narrow user-level permissions later, never broaden them.

## Why Sandbox Runtime is an adapter

`@anthropic-ai/sandbox-runtime` (pinned exactly at `0.0.70`, Apache-2.0) is the first concrete OS-sandbox backend, isolated behind the core-owned `SandboxBackend` port. Core knows nothing about it; only the adapter module may import it (enforced by the architecture check). Its API is a beta research preview and may change; Siralos drives its CLI (never automatic setup, never UAC), normalizes its errors into `SandboxError` codes, and never exposes its configuration structures or command-string API through core. The adapter resolves `srt` on `PATH`, gates on the distribution's `package.json` naming the pinned distribution at exactly the pinned version (never `--version`, which the CLI reports unreliably), generates one per-execution settings file per run (offline network, deny-root-re-allow filesystem grants), passes the fixed shell plus the single approved word as argv words, and proves enforcement with a live canary (execution, exit passthrough, inside-grant write, outside-grant denial, grandchild reaping) on every probe before reporting availability. The production session uses this backend on Linux and macOS where the canary passes, takes the honest host refusal for a genuinely unproven configuration there, and uses the permission-only backend on Windows (ADR 0043).

## Platform support

- **Linux / WSL2**: Bubblewrap-based. The adapter resolves the pinned `srt` on `PATH`, version-gates on its `package.json`, and reports `available` only while its live canary passes on that machine right now (execution, exit passthrough, inside-grant write, outside-grant denial, grandchild reaping); a missing or drifted runtime is `dependency-missing`, a failed canary is a probe failure. It never disables AppArmor, changes sysctls, installs packages, or falls back to host execution.
- **macOS**: Seatbelt-based, under the same resolution, version gate, and live canary. Apple Events are never enabled; `open`/`osascript` escape behaviour is not allowed; network isolation is never weakened.
- **Windows**: Command execution is **permission-only** (ADR 0043). The `bash` default tool runs the exact approved invocation (`cmd /c`, closed stdin, the plan's environment and working directory, bounded streams with hard caps, wall-clock timeout, and cancellation that kill the direct shell child). The approved command holds the launching account's filesystem and network access; Siralos claims no filesystem isolation, no network isolation, and no process-tree guarantee beyond killing the shell child. The direct (unapproved) path refuses before any spawn, and approval remains the only authority. The Sandbox Runtime is not driven on Windows: its native backend requires a one-time elevated setup and a host-read allowlist the pinned runtime cannot express reliably (per-execution filesystem grants are unsupported, and ACL stamping cannot override inherited well-known-group read access), so Siralos never reports it generally executable there. `process.run` and Git inspection remain refused on Windows; no Godot probe runner exists in this repository on any platform, and `/godot-*` input gets unknown-command honesty. A skipped live probe is never a pass.

## Profile configuration lifecycle

The Sandbox Runtime manager is shared; Siralos never lets a later request execute under an earlier profile's configuration. Each request carries its own per-execution configuration covering the full effective filesystem and network policy (workspace read-only vs read-write, protected paths, the current run's private directory, the host-read allowlist), so a request can never inherit broader permissions from a previous profile. When the effective configuration of a session-level request changes, the manager is reset and reinitialized before use; the profile is only reported as active after initialization succeeds, and transitions are serialized with command execution.

## Protected paths

The `develop-offline` profile denies writes to `.git/`, `.siralos/`, `.env`, `.env.*`, `*.pem`, and `*.key` inside the workspace even though the workspace is writable. Protected-path matching folds case on Windows and macOS (macOS volumes are treated conservatively as case-insensitive), so `.GIT`, `.Git`, `.ENV` and equivalent variants cannot address protected paths; the fold applies during preparation and again immediately before mutation, including for new files whose final component does not yet exist. Windows junctions and reparse points cannot alias protected directories because mutation targets must resolve canonically inside the workspace. Environment filtering remains mandatory regardless; filename protection is defense in depth, not the primary safeguard. Where a backend cannot protect creation of a previously nonexistent matching file (a documented Windows glob-expansion limitation), that platform difference is documented and the backend's own behaviour governs. The declarative UI document (`.siralos/ui.toml`) is protected configuration in the same sense: model tools cannot touch it, and the host reads and writes it only through the observed-byte + atomic-writer path ([ADR 0039](docs/adr/0039-modular-terminal-ui-components.md)).

## Workspace read containment

Provider-accessible workspace reads (the `workspace.read` capability behind the
live `read` tool, `workspace.list`, `workspace.search`, and checkpoint
reconciliation file-state inspection)
are contained by validation-time resolution: every model-facing path is
lexically validated (NUL, empty, absolute, drive, parent traversal),
joined against the canonical workspace root, canonicalized, and re-checked
for containment, so traversal, absolute paths, and symlink/junction/reparse
escapes that exist at resolution time are rejected. Listing and search
never follow symlink entries discovered during traversal (they are
reported or skipped), and a symlinked parent is allowed only when its
canonical target stays inside the workspace. Exact reads use a bounded
complete read (EOF-verified): one short read is never treated as EOF, a
partial prefix is never returned as complete content, a file over the
bound is rejected with the typed too-large outcome, and the returned
SHA-256 covers exactly the accepted bytes.

The canonicalize-then-open mechanism validates the path before the
operation; it does not bind the opened object against a same-user process
that replaces the target or a parent directory between validation and
open. That identity-bound guarantee requires directory-relative
primitives and is provided only where this document says so (checkpoint
preimage verification is handle-bound as described above; mutation,
Git, and probe surfaces that need identity-bound writes or launches
remain unavailable). Checkpoint records can never widen read scope:
reconciliation file-state reads resolve the canonical parent inside the
workspace and fail closed (`sha256: null`) on any escape, exactly like a
linked target.

Two audited exceptions to the workspace-wide unsafe prohibition are accepted
for the same guarantee: [ADR 0041](docs/adr/0041-adapter-scoped-unsafe-waiver.md)
permits exactly two Windows-only files in `siralos-adapters`.
`workspace/handle_dir.rs` calls `GetFileInformationByHandleEx`, so a directory
listing can be enumerated from an already-authorized handle instead of a
reconstructed pathname. The Windows-test-gated `workspace/handle_mutation.rs`
calls `NtSetInformationFile` with ordinary `FileRenameInformation` and
`FileLinkInformation` (replacement disabled) for the tested held-file
rename-to-quarantine and no-clobber link primitives. The workspace lint stays
`forbid`, each file is at `deny`, and the architecture check enforces the
crate, the value, the exact paths, the Windows gate, and a `SAFETY:` note per
unsafe block. The handle-bound read, listing, and search adapters are the
Windows production surface for the one-run scoped session started by
`siralos --permissions` or by `/permissions` inside the interactive TUI;
ordinary launches keep the name-based read routes and the limits described
above. The mutation adapter has no production scoped Edit caller yet, so
product scoped Edit remains unavailable pending Host path-grant,
exact-approval, checkpoint, and recovery integration.

## Instructions, knowledge, and security authority (ADR 0017)

> **Status note (retired surface).** The structured project-knowledge module
> and its `knowledge-revisions` replay subject were retired on 2026-11-24. No
> live `KnowledgeCoordinator` exists in this repository; the frozen records are
> history and never execute. The authority-class rule below remains the
> contract for any future knowledge surface.

Instructions, historical knowledge, history/evidence, and security policy are distinct authority classes and are never interchangeable:

- **Security policy** is host-owned and outside every instruction or knowledge structure. Neither project instructions nor any retained knowledge record can enable a tool, grant a permission, override sandbox policy, approve a mutation, or override a TaskContract.
- **Behavioral configuration** (`AGENTS.md` at any workspace depth, `.siralos/**`) is protected by the shared classifier: ordinary `workspace.write` never covers it, and every mutation surface (the pure change-set validator and the standalone create/edit/delete write targets) rejects a behavioral-configuration change before any write, approval, or checkpoint. The dedicated protected-configuration authorization path is future work and is never offered at this stage.
- **Project instructions** are scoped guidance bound to exact file revisions. A project `AGENTS.md` claiming unrestricted network access, sandbox disabling, or bypassed approvals is surfaced as guidance only; the host deny remains authoritative (final-boundary behavior fixtures 7, 23, 49).
- **Project knowledge (retired)** was untrusted factual context with provenance, confidence, freshness, and expiry. Policy-shaped candidates (e.g. "Shell access is allowed.") were conservatively rejected at the single-writer `KnowledgeCoordinator`; known secrets were never stored as knowledge or exposed in projections (fixture 24). Knowledge was framed as factual context in the provider request and never appeared in the same authority class as instructions (fixture 21, 50). The coordinator and its replay records are frozen history only.
- **History/evidence** records what happened; it is never promoted to knowledge without an explicit host-verified authority decision, and knowledge is never promoted to instruction.

## Reference and research boundaries (ADR 0018)

External material is governed by the same authority separation as instructions and historical knowledge, plus structural read-only enforcement:

- **Read-only is enforced structurally, not just instructionally.** References have no mutation surface at all: the workspace mutation tools never cover reference roots (reference paths are rejected before any write, approval, or checkpoint), and there is no reference write tool. Nothing in reference content is ever executed — repository materialization itself is `unavailable` at this stage because it would require sandboxed Git execution, and the production materializer and cache store are fail-closed no-ops that perform zero filesystem operations. Nothing is created, fetched, or deleted (behavior fixtures 15, 51).
- **Reference repositories and READMEs are never trusted.** A reference is untrusted data with a trust _class_ (`explicit-user` / `trusted-project` / `untrusted-project` / `managed`) that is metadata for policy decisions — it never changes what the tools may do. Reference content cannot enable a tool, grant a permission, override policy, or appear under instruction authority; it surfaces only under bounded evidence sections (fixtures 12, 13, 22, 53).
- **No secret values in reference configuration.** Reference declarations are parsed strictly with unknown keys rejected, so a secret cannot hide inside a declaration; descriptions and aliases are bounded and sanitized in display. Provider-private continuation data and secrets never enter research evidence (fixture 30).
- **Path containment.** Reference paths are root-relative with the same containment class as workspace paths: no absolute paths, no surviving `..`, symlink escapes rejected against the canonical root, null bytes rejected, backslashes treated as separators everywhere. Reference roots must resolve outside the workspace namespace (checked by the registry at resolution and refresh, re-verified at access time), and workspace tools cannot address reference content through crafted paths or traversal (fixtures 2, 2b, 3, 4). Managed cache paths are never model-facing.
- **Network policy for research: denied by default.** The `research.fetch` capability is `deny` in every built-in profile, and the `ResearchService` gates on it before any source port is invoked — `ask` is refused too (no approval protocol exists in this milestone), and denied research never invokes a configured source port (fixture 52). Research is bounded (download/document/section caps with truncation disclosure), cancellable (caller abort plus a service timeout that aborts the source), provenance-bearing (requested vs resolved revision, explicit version-fallback marking), and service-bound to the exact active task id plus TaskContract revision; a stale result is discarded before return or evidence retention.
- **No auto-trust of remote content.** Research documents are normalized bounded text; the transport is https-only with bounded redirects, an exact per-source DNS-host allowlist applied to the initial request and every redirect, default HTTPS ports only, no URL credentials, and one absolute redirect-chain deadline. A research document remains evidence; it is never promoted to knowledge, instruction, or security policy (fixtures 23, 24).
- **Fail-closed posture.** Real repository materialization is unavailable at this stage: the production repository resolver reports `unavailable` (no sandboxed Git execution, nothing spawned, nothing fetched), the managed cache is a no-op, and local-directory references are direct read-only roots. Nothing is created or fetched; unavailable is reported loudly, never passed.

## Self-reference and capability diagnostics (ADR 0019)

Siralos inspects itself through host-owned read-only surfaces with the same
authority separation as everything else:

- **Host-owned, not model memory.** The `@siralos` self-reference and the
  capability doctor describe the exact installed runtime from installed
  package metadata, the command catalog, capability ids, profile ids, and
  the registered tool surface. Model training memory can never override
  them: if memory claims a feature the installed build does not have, the
  host-grounded current state wins (behavior fixture 32).
- **The doctor is read-only.** `siralos --doctor` never installs
  dependencies, modifies config, changes permissions, downloads tools,
  mutates the workspace, creates checkpoints, refreshes references, or
  starts services. Remediation is instructions only; there is no auto-fix.
- **Default doctor is offline and non-paid.** No network requests, no live
  provider probes, no reference fetches, no engine launches. A controlled
  transport attached to the research service is never invoked (effect
  test 46); a fixture workspace, its checkpoints, and its git index are
  untouched (effect test 47).
- **Capability states are distinct.** supported ≠ configured ≠ available
  ≠ projected ≠ authorized. A `CapabilitySnapshot` is observation, not
  policy — it grants nothing; SandboxBackend stays authoritative for
  enforcement capability and ToolProjector stays authoritative for
  model-visible tool state (the doctor queries both through its sources
  port and never re-derives resolution; architecture-enforced).
- **Fail-closed reporting.** If a required sandbox profile cannot be
  enforced, the doctor reports `fail`, never "warn but usable", and never
  an unrestricted fallback. Recovery/LSP/check-only capabilities are
  reported separately as approval-required (policy rule) and never
  triggered by the doctor, with their execution state reported
  truthfully — currently `unavailable` at this stage.
- **No secrets in reports.** Doctor checks report credential _names_ and
  presence only, never values. The safe report (`--report-safe`) drops
  details/remediations, sanitizes summaries (absolute paths and
  credential-shaped tokens), and excludes source content; it keeps OS
  family/Node major/version and is NOT anonymous (effect test 48).
- **Task snapshots are facts.** The doctor may report differences between
  a running task's immutable runtime snapshot and the current global
  configuration; it never mutates the running task (behavior fixtures
  23–24).

## Environment filtering

See "Credential isolation" above. The allowlist keeps only variables required to run ordinary development tools (`PATH`, `SystemRoot`, `WINDIR`, `COMSPEC`, `PATHEXT`, `HOME`, `USERPROFILE`, `TEMP`, `TMP`, `TMPDIR`, `LANG`, `LC_ALL`, `TERM`), then applies Siralos-fixed values (`NO_COLOR=1`, `FORCE_COLOR=0`, `TERM=dumb`, `GIT_TERMINAL_PROMPT=0`). Home and temporary-directory values pass through from the parent; there is no Siralos-controlled replacement today.

## Approved workspace mutations

> **Status note (amended corpus).** The `write`/`edit` design below is **offered** through the default tools behind per-action approval with auto-checkpoint (the `default-tools` subjects pin the outcomes, ADR 0038). `workspace.delete_file` stays fail-closed as `unavailable` (no delete tool exists by D5), and so do the legacy `workspace.create_file`/`workspace.edit_file` entry points (the frozen oracle deliberately pins that legacy surface unavailable). Checkpoint undo is **offered** as the user `/undo` family (`/undo`, `/undo <id>`, `/undo --last`): applied `write`/`edit` records with verified preimages restore byte-exactly behind an explicit confirmation (the `undo.*` subjects pin the outcomes); the model gets no undo tool. The retained layer is the core contracts, the reusable tested primitives, and the filesystem checkpoint store; approvals for mutations are requested exactly once per approved action.

Write tools (`workspace.create_file`, `workspace.edit_file`, `workspace.delete_file`) would run through the full stack: capability policy, a complete reviewable diff, one-time user approval, workspace path safety, protected-path enforcement, hash-based conflict detection, a serialized mutation lock, and post-write verification.

- Approval means **apply this exact prepared mutation once, bound to a digest of the immutable plan**. The approval request carries a SHA-256 digest over the plan (path, operation, before/after content hashes); `apply` verifies the plan it is asked to execute against that digest and refuses any mismatch. It never means future edits, process execution, network access, broader workspace roots, disabled protected paths, or another sandbox profile.
- Providers cannot approve their own actions, set approval defaults, hide diffs, modify policy, or retry a denied request without producing a new proposal that requires a new approval. An ordinary tool whose capability requires approval but that cannot produce a reviewable immutable plan is denied without execution (fail closed); approval is not inferred to apply to future tools.
- A mutation does not execute when: the policy denies it, the profile forbids writes, no reviewer is available, the user rejects, the reviewer times out, the reviewer's input reaches EOF, the reviewer throws, input is invalid, the target changed after preparation, a path is protected or escapes the workspace, a target or parent is a symbolic link, the file is unsupported, the preview is oversized, preconditions cannot be revalidated, the write fails, or post-write verification fails.
- `workspace.write` is `ask` under `develop-offline` and `deny` under `inspect`; under `inspect` write tools are not sent to the provider at all. There is no `autoApproveEdits` setting and no workspace-write `allow` option in the public configuration.
- Exact SHA-256 hashes are the conflict precondition; the `read` tool (capability `workspace.read`) returns the complete-file hash. Timestamps and file sizes are never conflict preconditions. Preconditions are revalidated immediately before the irreversible commit point, and every commit is identity-bound with an absence-preserving primitive: the target is first displaced to a same-directory quarantine (an atomic displacement of exactly the object at the target), the displaced object is hash-verified against the approved state, and the staged content is then committed with an exclusive hard link that atomically requires the destination to remain absent (fails on `EEXIST`) — a rename is never used for the commit or the rollback, so a target that appears after the quarantine displacement is never overwritten. Rollback restores the quarantined original with the same absence-preserving primitive; if a newer object occupies the target, the operation returns an explicit uncertain/conflict result that preserves both the quarantine and the later target and never reports success. The committed target is verified (type, bytes, hash, expected post-state) before the quarantine is released, and exclusive creation verifies every parent component's identity immediately before the open and proves the created object's identity (handle vs path) before any byte is written, so a parent swapped for a link is detected before any write and cleanup removes only the identity-proven object. A target or parent swapped after approval is therefore a `conflict` or `failed`/`uncertain` recovery, never an overwrite or delete of unapproved content. Where the filesystem cannot provide the absence-preserving primitive (hard links unsupported), the operation fails closed.
- Protected paths (`.git/`, `.siralos/`, `.env`, `.env.*`, `*.pem`, `*.key`, Siralos configuration, sandbox metadata, anything outside the workspace) cannot be overridden by approval or provider requests, are applied again immediately before mutation, and are matched case-insensitively on Windows and macOS (treated conservatively as case-insensitive), so `.GIT`, `.Git`, `.ENV` and equivalents cannot address protected paths. Windows junctions and reparse points are rejected through canonical containment.
- Mutations are serialized in-process; temp files use unpredictable names, stay in the target directory, are hidden from listings, and are cleaned up after success or failure. Cancellation before the commit section prevents mutation; once the irreversible commit point is reached, cancellation cannot interrupt verification and lifecycle finalization. Every replacement and every deletion first moves the target to a same-directory quarantine (an atomic displacement of exactly the object at the target), verifies the displaced object against the expected hash, and only then commits through the exclusive absence-preserving hard link — so a substituted or externally-changed target is detected and restored on every platform, never silently destroyed, and a target that appears after displacement is never overwritten. The quarantine (potentially the only remaining copy of the original) is kept until the new content is verified and the checkpoint lifecycle is durably finalized; rollback conflicts and failures report an explicit uncertain state naming the recoverable quarantine, and the only valid copy is never unlinked before replacement is committed. Undo uses the same quarantine discipline in both directions (undo-delete and undo-create included), so a later user change is never overwritten by a rollback.

## Declarative module application (ADR 0040)

`[modules.<id>]` entries in workspace `siralos.toml` are Host-controlled
desired state. Startup and `/rebuild` resolve each declaration before any
lifecycle mutation, verify the manifest id, the optional declared digest, the
manifest digest, and any named component bytes, then install/enable/activate
through the existing `ModuleHost` gates. A malformed whole document aborts the
pass without changing any module; a malformed or unresolvable individual entry
is reported and skipped, retains its previous working state, and does not block
the session. A changed module is staged before the old host is deactivated or
uninstalled, so a failed replacement leaves the previous working module in
place.

Startup activation executes a declared component's guest `bind`. The
activation request uses an empty `HostAuthority`: a module that requests any
capability cannot obtain it from a declaration, and activation fails and is
reported. The guest remains bounded by the existing fuel, input/output,
host-call, and component-byte limits, and by workspace containment and
protected-path checks. Declarations grant no network, subprocess, filesystem,
checkpoint, or approval authority.

The opt-in prebuilt `rust_outline` plugin follows a stricter rule: the
workspace declaration only requests it, and activation requires one
`moduleApproval` object in the trusted user configuration with the exact module
id, ABI (`siralos:rust-source-outline@0.1.0`), and component SHA-256. A missing
or mismatched tuple leaves the tool unregistered; a matching tuple is checked
before compilation, and the compiled component's typed export and linkage are
validated once after compilation, before registration. `profileApproval`
covers parsed `[profile]` semantics and deliberately excludes
`[modules.<id>]`, so it never authorizes this artifact.

`/rebuild` applies module declarations only. It never re-reads or applies
`[profile]`, never writes `siralos.toml`, and never creates or updates
`siralos.lock`; startup and `/rebuild` treat existing lock files as verify-only.
The explicit Windows `siralos profile lock` command is the one writer; it
recomputes the advisory lock from the approved scoped profile and prebuilt
outline record. `[profile] modules` is accepted for compatibility but ignored
with a startup notice.

## Git inspection and recovery checkpoints

> **Status note (fail-closed).** Git inspection is **unavailable at this stage**: the adapter requires verified Siralos-owned private run directories for every sandboxed Git process, and private run-directory creation and cleanup stay closed by the same ported-parity decision until a reviewed amendment proves directory-relative (openat/mkdirat-style) creation and delete-by-handle cleanup (the frozen records pin this surface's typed `unavailable`, not the run-directory primitive itself) (a same-user process could otherwise substitute a verified parent between identity verification and a pathname-based create, and pathname-based cleanup could delete a substituted object). Nothing Git-related executes. The design below documents the mechanically sound shape that becomes available when an identity-bound run-directory primitive exists: read-only, narrowly executed, and always inside the sandbox — only fixed inspection commands (`git --version`, `git rev-parse`, `git status`, `git diff`) through a dedicated adapter that uses no shell, fixed argument arrays, and an allowlisted subcommand set, executed through the `SandboxBackend` under `validation-offline` with network denied, writes limited to the exact private run directory (the repository is never writable), host reads limited to the repository root and the trusted Git runtime roots, and a confined process tree — so repository-, worktree-, attribute-, environment-, or configuration-controlled helper code (for example clean filters, fsmonitor, diff drivers, pagers, credential helpers) can never run on the host, and any helper Git executes runs inside the same confinement. When the backend cannot enforce the boundary (host-read allowlist, read-only workspace, network denial, process-tree confinement), the adapter reports Git inspection unavailable and Git is never spawned; the adapter itself never spawns a process (enforced structurally by the architecture check).

Command-line overrides are **defense in depth**, not the boundary: the mechanisms that can be enumerated are disabled mechanically (`core.fsmonitor` and the builtin fsmonitor switch, shell aliases — each allowed subcommand is mapped to itself — pagers (`--no-pager` plus pinned `GIT_PAGER`/`PAGER`), external diff programs (`--no-ext-diff`, `diff.external=`), text conversion (`--no-textconv`), credential helpers and prompts (`credential.helper=`, `core.askPass=`, `GIT_TERMINAL_PROMPT=0`), and optional index locks (`GIT_OPTIONAL_LOCKS=0`)). Repository-selected helpers that cannot be enumerated or disabled from the command line — notably `filter.<name>.clean`/`smudge`/`process` filters selected through `.gitattributes` — are NOT claimed to be disabled: their only containment is the enforcing sandbox, and on any host where that sandbox cannot be proven Git is unavailable and never spawned. The confinement test from the removed TypeScript tree (`packages/adapters/src/git/cli/git-helper-confinement.test.ts`) is TS-era archived evidence (freeze v32 at `5da5cde`), not live enforcement: the Rust Git-inspection surface it guarded reports `unavailable` under the ported-parity fail-closed posture (status note above), so no Git process ever spawns and there is deliberately no live counterpart. Containment of repository-selected helpers therefore rests on that unavailability, and the archived test records what would prove helper containment **only when it actually runs against a real enforcing sandbox and observes the denial**: a hostile clean filter records structured bounded outcomes (`filter-ran`, `repo-write-denied`/`repo-write-succeeded`, `network-attempted`, `network-connected`, `network-error:<bounded-code>`, `network-timeout`) into a sandbox-private result channel (its Siralos-controlled HOME inside the private run directory, the only location the profile permits it to write). The filter connects to a **controlled loopback endpoint** that the test first proves reachable from an ordinary unsandboxed client (positive preflight) and keeps listening through the run; the test fails unless the filter executed, its repository write probe was denied, its network attempt ended in a bounded failure (never a connection, never a timeout), the controlled listener received no sandboxed connection, and the repository bytes are unchanged. A socket error is attributed to sandbox enforcement only through that controlled comparison — never by the error code alone. A skipped or unavailable sandbox is reported as skipped, never as passed, and absence of a marker is never treated as proof of denial. The environment is sanitized at the process boundary: repository-redirecting and config-injecting variables (`GIT_DIR`, `GIT_WORK_TREE`, `GIT_INDEX_FILE`, `GIT_CONFIG_COUNT`/`GIT_CONFIG_KEY_*`/`GIT_CONFIG_VALUE_*`, `GIT_CONFIG_PARAMETERS`, askpass/ssh helpers) are stripped even if a caller passes them, and `GIT_CONFIG_NOSYSTEM=1` prevents machine-wide configuration from being read. The resolved executable is re-verified (canonical identity, regular non-link file) immediately before every launch request; byte-for-byte binding to the spawned image is impossible without an exec-by-handle primitive and is not claimed — whatever bytes launch remain inside the enforcing boundary. Output is bounded on raw byte counts with a streaming UTF-8 decoder (truncation never splits multibyte sequences), timeouts and cancellation apply, and structured diff summaries come from NUL-delimited machine-readable numstat data (exact paths including spaces, tabs, unicode, newlines, backslashes, and quotes) rather than human-oriented quoted diff headers. Providers may only select schema-validated high-level options (diff scope, workspace-relative paths) — never raw Git arguments. There is no Git write capability: staging, commits, reset, restore, checkout, clean, stash, branches, worktrees, and remotes are absent, and the architecture check rejects Git mutation command strings and spawn argument lists in runtime code. Repository roots must equal the workspace root; a parent repository never broadens the workspace. Truncated output is reported through explicit truncation flags, not a separate error code.

Every approved workspace mutation first records a durable Siralos-owned checkpoint: versioned metadata plus the exact pre-change bytes, stored outside the workspace at `~/.siralos/checkpoints/<workspace-fingerprint>/<checkpoint-id>/` (fingerprint = SHA-256 of the canonical workspace path). Checkpoints never depend on Git, the Git index, or the working tree; non-Git workspaces get identical protection. Approved `write`/`edit` mutations record a checkpoint automatically before applying (amended corpus); the legacy mutation entry points still fail closed as `unavailable` before recording — and `/checkpoints` may still list historical checkpoint data from earlier sessions if any exists; the filesystem checkpoint store and its startup reconciliation are tested internal code, while the former mutation preview/approval/conflict/application logic is deleted and the identity-bound commit design below is documented but not offered until a mechanically identity-bound commit primitive exists.

- **Checkpoints contain local source-code copies.** Preimages may be source code or configuration text. They stay on the local machine: they are never sent to providers, never returned to providers (the store's `loadPreimage` is internal to the undo service), never listed by `/checkpoints`, never indexed by `workspace.search`, and never included in workspace listings. Metadata is bounded and validated on load; preimages are hash-verified against their metadata on read.
- **Storage is fail-closed and tamper-resistant.** Checkpoint metadata is written atomically with private permissions where supported (Windows mode bits alone are not equivalent to POSIX ACL enforcement); every path under the checkpoint root is validated with no-follow semantics on every operation — each component is lstat-checked for symlinks, the leaf must resolve canonically to its logical location (rejecting junctions and reparse points on Windows and links inserted after startup), and the root itself must remain a non-link directory outside the workspace; metadata whose fingerprint or relative path does not match the active workspace is rejected; sizes are bounded; preimage and metadata paths cannot be redirected to shared or attacker-selected paths. Retention is bounded (100 checkpoints / 100 MiB per workspace) and **automatic pruning evicts only verifiable terminal records under capacity pressure**: when a new checkpoint would exceed the count or byte bound, capacity enforcement prunes oldest-first — terminal non-restorable states (`undone`, `abandoned`, `conflicted`, `uncertain`) before `applied` (whose undo window closes), each oldest-first by creation time then id — while `prepared` records (pending intent) are never evicted. Only a record whose metadata verifies is evicted, as a whole `cp_<id>/` directory (`metadata.json` plus `preimage.bin`); failing to prove capacity because any existing checkpoint's metadata or preimage is missing, unreadable, invalid, oversized, linked, or size-inconsistent — or any unexpected files, directories, links, or special files beneath the store — fails closed with a typed storage-limit refusal before any write, and unexpected content is never repaired, deleted, renamed, truncated, or quarantined. If nothing evictable remains, creation refuses before any write. The 100 MiB limit measures the total actual regular-file bytes beneath the workspace's checkpoint directory, including every `metadata.json` and every `preimage.bin` byte (filesystem allocation overhead is outside this logical byte limit); metadata-declared lengths are never trusted as disk accounting, and the proposed checkpoint's exact serialized metadata and preimage bytes are counted before any write. Only the exact `cp_<valid-id>/metadata.json` + `cp_<valid-id>/preimage.bin` layout is accepted: unknown files, nested directories, temporary files, case-variant duplicate names, links, special files, or entries that cannot be inspected make capacity unverifiable and block new checkpoint creation, and the store never repairs, deletes, renames, truncates, or quarantines unexpected content — the entire tree is preserved for manual inspection. No checkpoint entry is ever skipped during retention: an entry whose storage contribution cannot be safely determined makes capacity unverifiable and blocks new checkpoint creation. The capacity check-to-write sequence is not atomic against a same-user process modifying the checkpoint tree concurrently: no atomic global quota enforcement is claimed, and a reviewed reopening of any closed storage surface would have to prove directory-relative identity binding rather than rely on a pathname recheck. Existing checkpoints are preserved for manual inspection, and `/checkpoints` keeps listing them.
- **Checkpoint integrity is content-verified, handle-bound, stability-bound, and operation-bound.** Every declared preimage is read through a shared bounded verifier and the exact bytes read must equal the metadata byte length and SHA-256 — file size alone is never treated as proof of content, so a same-size corrupted preimage, a metadata hash that no longer matches, or a preimage that grows, shrinks, disappears, becomes unreadable, or is substituted during inspection makes capacity unverifiable and is never repaired or deleted. Verification is bound to the inspected file's identity, never to content equality: the pathname is lstat'd (dev/ino snapshot, non-link regular file required), opened read-only (`O_NOFOLLOW` where the platform exposes it), and the opened handle's identity must equal the inspected snapshot. It is additionally bound to the object's content STATE through a pre-read/final stability snapshot captured from the opened handle before any byte is read — `dev`, `ino`, `size`, `mtimeNs`, `ctimeNs` (bigint) — and re-verified after the read loop: the handle must still be a regular file with identical identity, size, and mutation timestamps, and the pathname must still resolve to that exact object. A same-inode in-place rewrite during verification changes size and/or mutation timestamps and is refused even when the bytes happen to match; restoring `mtime` cannot hide a changed `ctime`, which user space cannot set. This is detection of mutation between the pre-read and final snapshots — never atomic protection against a modification occurring after final verification. Reading is a bounded loop with an explicit offset: one short read is never treated as EOF, and reading continues until EOF, `maxPreimageBytes + 1` collected bytes, cancellation, deadline expiry, a read error, or an identity mismatch, with cancellation and deadline checked between reads. Platform guarantees: on Windows `O_NOFOLLOW` is unavailable, so the open may follow a reparse point and the handle/path identity and stability comparisons carry the binding; on filesystems with unusable identity or stability fields (zero `dev`/`ino`, unrepresentable timestamps) verification fails closed rather than claiming a binding it cannot prove; no stronger no-follow guarantee is claimed on Windows. Configured preimage limits are capped at `MAX_SUPPORTED_PREIMAGE_BYTES` (64 MiB): larger configured values are rejected at store creation (never silently clamped) so an unchecked configuration value can never drive a proportional allocation. Checkpoint operations are bound to their before/after existence states (create: absentâ†’present; update: presentâ†’present; delete: presentâ†’absent) by one shared validator applied to prepared records and stored metadata alike: a prepared record declaring any other combination is refused before any write, and historical metadata declaring an invalid combination fails closed as unverifiable capacity and is never repaired or deleted.
- **A mutation never runs without its checkpoint.** If checkpoint recording fails, the workspace is not modified. If finalization fails after a successful apply, Siralos reports an uncertain recovery state instead of success, and startup reconciliation resolves it from the recorded before/after hashes.
- **Undo is strictly hash-gated.** `/undo` (and `/undo <checkpoint-id>`) requires the current file to match the checkpoint's recorded post-state exactly, revalidated after the explicit confirmation and immediately before the destructive commit; any later user or external change is a `conflict` and nothing is overwritten. Undo shows the exact restore (target, byte count, preimage digest), requires an explicit confirmation, restores through the atomic compare-and-swap writer with post-restore verification, and marks the checkpoint `undone` only after verification. Startup reconciliation resolves the undo commit ambiguity (a crash between restore and the state update is classified as undone). There is no force undo, no redo, and no provider-accessible undo; providers can never list checkpoint preimages. Restores re-apply the mutation gates (containment, protected paths); prepared, uncertain, conflicted, foreign-tool, protected, and escaping records refuse typed. Restore narrowing: only the addressed record's own unverifiable metadata or preimage blocks its restore — unrelated stray store content never disables undo of a valid record and is never repaired, deleted, or quarantined (unexpected content still blocks capacity checks for new checkpoints, without repair).

## Recovery-mode project probing (ADR 0009)

> **Status note (absent surface).** Recovery-mode project probing is **specified as contracts, bounded static preparation, a one-time approval protocol, diagnostics, and truthful reporting — with execution surface absent from this repository**: no recovery runner exists here, so no mirror is created, no approval is requested, and nothing executes. This absence is a deliberate ported-parity choice pinned by the frozen TypeScript oracle, not a limitation of Rust or another implementation language. The binding requirements that any future reopening must still satisfy remain concrete: execution by a verified handle rather than a re-opened pathname, creation bound to a verified parent object, and deletion by handle. There is no runner to refuse, approve, create, or delete: no mirror is created, no approval is requested, and nothing executes. The design below is the documented, architecture-enforced shape for a future identity-bound execution primitive.

The recovery probe is the first moment Godot can execute project-authored code (`@tool` scripts, editor plugins, GDExtensions) and generate cache state, so it is never pointed at the source workspace:

- **The source workspace is never opened by Godot.** A disposable mirror is the intended only project directory, constructed by Siralos at a private run root with fixed copy policy (regular files/directories only; symlinks, junctions, and special files rejected; generated/metadata directories never copied; `.gitignore` never a security policy) and bounded (100,000 files, 4 GiB total, 512 MiB per file, 1024 bytes per relative path, 64 levels of depth, 120 s deadline). Every copied byte is hash-verified against its source and the mirror is reverified immediately before launch; any addition, deletion, replacement, rename, or content change between preparation and execution is a `conflict` before Godot launches.
- **Recovery mode is required, not optional.** The engine must advertise `--recovery-mode`, `--editor`, `--headless`, and `--path`; the fixed Siralos-owned invocation is `<godot> --headless --editor --recovery-mode --path <mirror> --quit-after <bounded-count>` with no shell and never `--script`/`--scene`/`--import`/export/LSP/DAP/debug options. The architecture checker enforces the boundary structurally (required pairing, forbidden options, no literal or workspace-root project path, no concatenated or imported argument arrays).
- **Every probe requires explicit one-time approval** of a fresh static risk manifest (project file hash, engine identity/version, tool scripts, enabled editor plugins, GDExtension descriptors and referenced libraries, autoloads, .NET projects, bounded authored-file manifest digest). The prepared-probe digest also binds the fixed command, mirror policy version, sandbox profile, and limits. Prepared probes are single-use, expiring (10-minute TTL), bounded (8 concurrent, 8 MiB aggregate), explicitly disposed on denial/abandonment, and cleared on session shutdown. Any change to the project or engine after approval is a `conflict`; approvals are never reused or persisted. Approval never replaces sandboxing; an ordinary `Tool` with an `ask` capability can never execute outside the protocol.
- **The engine runs under the internal `godot-recovery-probe-offline` profile**: the source workspace is never writable and excluded from the host-read allowlist; the mirror and sandbox-private home/temp are the only writable roots; network denied; stdin closed; process tree confined; minimal environment minus Godot editor-path overrides and `LD_PRELOAD`/`LD_LIBRARY_PATH`/`DYLD_*` injection variables.
- **Diagnostics are untrusted and bounded.** Per-stream 1 MiB output caps, retained-line caps, well-known-marker-only classification, control-character sanitization; all engine output, diagnostics, filenames, and generated metadata are untrusted and never reveal private absolute paths; the terminal's single sanitization boundary remains authoritative. A nonzero engine exit is never success merely because expected output files exist.
- **Generated state stays private.** `.godot` data is collected only inside the mirror (bounded), never copied into the source workspace; authored/generated state is compared without assuming recovery mode is perfectly safe; no suppression claim (tool scripts, plugins, GDExtensions, autoloads) is made without a live observation, and while execution is unavailable the live conformance probe is reported skipped, never passed.
- **Workspace integrity is verified before and after** with a bounded baseline combining Git status (when available) with the deterministic authored-file manifest; any unexpected change is `workspace_changed` and never auto-reverted.
- **`--godot-doctor` reports the capability truthfully** in every report; `--godot-doctor --recovery-probe` exits nonzero (code 7) when the explicitly requested capability is unavailable or fails.

## Version-matched API knowledge and GDScript diagnostics (ADR 0010)

> **Status note (absent surface).** Exact-engine API knowledge generation and GDScript check-only diagnostics are **specified as contracts, adapters, static preparation, and truthful reporting — with the execution surface absent from this repository**: no fixed runners exist here, the knowledge cache does not exist here, no approval is requested, and nothing is created or deleted.

- **The engine-generated with-docs dump is the API authority, bound to three identities**: executable SHA-256, API dump SHA-256, and the Siralos knowledge schema version; any mismatch invalidates the profile, and a profile never silently survives an executable fingerprint change. `latest` manual docs never silently guide a stable project (stable engines map to their exact `<major>.<minor>` manual channel; prerelease/custom map to `unverified`).
- **Cached API documentation is local generated data, not trust data**: it is never executed, never interpreted as Siralos instructions, cannot affect permissions, cannot register tools, cannot select executables, and reaches the provider only as bounded tool-result data. The provider cannot request raw index files or the raw dump and cannot change the engine profile.
- **`--check-only` is the security-relevant diagnostic invariant**: the only legitimate `--script` invocation is `--headless --path <disposable-mirror> --script <mirror-script> --check-only`, structurally enforced (mirror-only paths, no scene/editor/import/LSP/DAP, source workspace never the `--path`). If the engine does not advertise `--check-only`, the check refuses as unsupported and the script is never run normally.
- **Diagnostics never touch the source workspace with the engine**: the disposable mirror (ADR 0009 architecture) is the only project directory; the source workspace is only read during static preparation (containment-verified, symlink-rejecting, size-bounded, identity-checked hashing).
- **Diagnostics remain one-time approved** (`godot.diagnose` is `ask` in every user-facing profile; there is no public unconditional `allow`). The approval binds the exact script hashes, risk-manifest digest, fixed command digest, sandbox profile, and limits; a changed script, project, or engine is a `conflict` requiring a new approval; prepared checks are single-use, expiring, bounded, and disposed on denial/abandonment/shutdown. The provider cannot choose Godot arguments and cannot approve itself.
- **A script parse failure is a valid diagnostic result**, never an infrastructure failure; infrastructure failures are distinct statuses. Diagnostic output is untrusted and bounded (control characters sanitized, mirror-absolute paths normalized away, per-script and per-run diagnostic limits with explicit truncation).
- **Source-workspace integrity is verified after runs**; any unexpected mutation is `workspace_changed`, further Godot process operations are disabled for the session, and nothing is auto-reverted.

## Bounded Godot GDScript LSP session (ADR 0011)

> **Status note (absent surface).** The GDScript language-session surface is **specified as contracts, transport, normalization, and truthful reporting — with the session surface absent from this repository**: no LSP runner exists here, so nothing spawns, no mirror is created, no port is opened, and no approval is requested.

- **The source workspace is never the LSP root.** The disposable mirror (ADR 0009 architecture) is the only project directory; `rootUri` is the mirror URI; source-workspace file URIs never enter initialization; provider-facing models carry workspace-relative paths only, and mirror absolute paths never leak.
- **Recovery mode is mandatory and the invocation is fixed**: `--headless --editor --recovery-mode --path <disposable-mirror> --lsp-port <allocated-loopback-port>`, structurally enforced; scene/script/import/DAP/debug/export/quit options are prohibited; no user-supplied Godot arguments exist.
- **The LSP channel is the only loopback exception** to the otherwise offline sandbox profile: the port is Siralos-generated, bound to `127.0.0.1` only, OS-assigned (race-safe), and never provider-controlled; external/LAN/public network stays denied. The network-isolation scope is reported truthfully (`loopback-only` only when the backend enforces a port-specific rule, `unverified` otherwise, `unavailable` when the backend cannot enforce external denial); port-specific loopback isolation is never claimed without enforcement.
- **LSP cannot mutate anything.** `workspace/applyEdit` and `workspace/executeCommand` are never implemented; unsupported server requests return MethodNotFound; completion `additionalTextEdits`/`command` attachments are dropped; insertText is returned as data and never applied; initialization advertises only diagnostics/hover/completion/definition.
- **One-time session approval** (`godot.lsp` is `ask` in every user-facing profile; no public unconditional `allow`). The approval binds the risk manifest, executable SHA-256 and version, mirror-copy policy, LSP capability set, sandbox profile, LSP policy version, and session limits; a changed project or engine is a conflict; prepared sessions are single-use, expiring, bounded, and disposed on denial/abandonment/shutdown; the provider cannot approve sessions, select ports/hosts, send raw LSP methods, or request edits.
- **Staleness fails closed**: the risk-manifest digest and executable identity are revalidated before every query; source/project/plugin/executable changes mark the session stale, shut it down, clean the mirror, and require a fresh approval; no stale mirror result is returned; mirror changes never propagate back to source; on shutdown the source workspace is verified unchanged.
- **Transport hardening**: bounded headers (32 KiB) and bodies (16 MiB), malformed Content-Length rejected deterministically, 128 pending-request bound, request timeouts, cancellation with `$/cancelRequest`, late/duplicate responses ignored safely, malformed responses reported as protocol errors, session lifetimes bounded (30 s startup / 10 min idle / 30 min max / 5 s shutdown).

## Bounded GDScript development workflow (ADR 0012)

> **Status note (absent surface).** The GDScript development workflow is **specified as contracts, change-set machinery, orchestration, and truthful reporting — with the change-set applier absent from this repository**: no applier exists here, so no write, lock, approval, or checkpoint occurs. A reviewed reopening must prove directory-relative (openat/renameat-style) identity binding, and the workflow refuses before any approval for a mutation, no checkpoint is ever created, and nothing executes. The orchestration below is tested internal code exercised through injected in-memory file primitives, scripted language/parser services, and the real filesystem checkpoint store.

- **The workflow never bypasses the approval or checkpoint services.** Every source mutation is an exact approved change set: preparation is read-only and freezes an immutable digest; the one-time approval binds to exactly that digest; application consumes the prepared change set once (never reusable) and runs the existing mutation lock, hash-gated preconditions, and per-file checkpoints before any file is written. A checkpoint failure applies nothing. There is no "approve all repairs" option, no automatic approval, and no provider self-approval.
- **The workflow start approval is narrowly scoped.** One one-time approval (`godot.development`, CLI-mediated) binds the request text, the project authored-file fingerprint, the engine fingerprint, and the immutable limits. It covers only the read-only validation context: LSP recreation after approved edits, `--check-only` parsing, API lookup, workspace inspection, and Git inspection. It never covers source mutations; each change set and each repair still requires its own exact one-time approval (`workspace.write` stays `ask` under `develop-offline`).
- **LSP recreation is revalidated, never assumed.** After an approved edit the language session is suspended before the edit (`closing_for_edit`); new LSP queries are rejected while it closes, and the edit never proceeds if the suspension fails. The fresh session is recreated only when the engine fingerprint is unchanged and the project delta equals exactly the approved change sets (capabilities, sandbox profile, and network policy unchanged); anything else is a `conflict` and the stale state is never served. While a workflow is active, `godot.lsp_session` and `/gdscript-lsp` defer to the workflow's session ownership.
- **Change sets are bounded and fully previewed.** At most 16 files, 32 exact replacements per file, a complete diff of 512 KiB, and 4 MiB of resulting bytes; every existing file requires its exact current SHA-256; creates require complete content and a nonexistent target; no binary files, no directory mutation, no provider-supplied unified diffs, no regex replacement; protected paths and workspace containment apply unchanged. A truncated preview cannot be approved (`changeset_too_large` requires splitting).
- **Validation gates cannot be skipped or reordered.** Changed `.gd` scripts run the fixed `--headless --path <disposable-mirror> --script <mirror-script> --check-only` invocation sequentially (ADR 0010 discipline); then a fresh LSP session starts and changed documents settle diagnostics deterministically; workspace integrity is verified against the workflow-start baseline, and any file that changed outside the approved change sets is an unexpected change reported truthfully, never reverted, and it invalidates the workflow (`conflict`). Git status is collected read-only; nothing is staged or committed.
- **Infrastructure failure is never source invalidity.** A parser invocation that cannot run, an LSP session that cannot start, or an expired validation budget keeps the approved source changes and ends the workflow `validation_failed`; a skipped gate is never presented as success. Validation errors (parser or LSP diagnostics) are repairable evidence: the provider proposes a focused repair that requires its own approval; denial or cancellation preserves already approved changes and ends the workflow truthfully.
- **Repair iterations are bounded and immutable** (3 repair proposals, 4 total iterations). The provider cannot raise these limits, cannot auto-approve repairs, and cannot trigger autonomous unbounded repair loops; budget exhaustion ends the workflow.
- **Partial application recovery is hash-gated.** A partial infrastructure failure restores only the files Siralos just changed, each gated on its current hash still matching the partially applied result, restored from the just-created checkpoint preimages; external changes are preserved and reported; outcomes are `apply_failed_recovered`, `apply_failed_partial_recovery`, or `apply_failed_uncertain` — success is never reported after partial application.
- **The source workspace is never a Godot project path**; runtime/game execution, scene execution, DAP, visual QA, and editor integration stay deferred; the workflow orchestrator and change-set executor import no Node infrastructure (architecture-enforced).

## Host-controlled planning (ADR 0020)

- **Planning depth is a host decision, never a model classification.** The
  deterministic `PlanningPolicy` routes `none | light | full` from
  host-visible task facts; the model never decides whether a plan is
  needed, and provider adapters never choose depth (architecture-enforced).
  `none` routing performs no planner call at all.
- **The planner is structurally read-only and advisory.** The planner
  registry contains no mutation, process, approval, checkpoint, or undo
  tools; the executor refuses every non-read-only tool at the runtime
  boundary; the ToolProjector `planning` mode hides the rest from the
  provider-visible schema. Only tools projected as `available` execute;
  visible-but-gated and fabricated hidden calls return failed tool results
  without execution. The planner cannot approve anything, cannot
  broaden capabilities, cannot mark validation or the task complete, and
  its private reasoning is never stored or forwarded.
- **Plan content never grants capability.** The plan model has no
  capability/policy surface; validation rejects policy-shaped claims
  ("enable unrestricted network", "disable sandbox") and secret-shaped
  content; sandbox, capability policy, approval, and checkpoint authority
  all remain outside planning. A rejected plan changes nothing.
- **Plan approval binds to the exact plan revision and TaskContract
  revision.** Approving plan rev N approves ONLY rev N; advancing the plan
  revision or the TaskContract revision invalidates the prior approval,
  and the runtime refuses stale approvals. **Plan approval never
  authorizes source edits or commands**: every mutation still requires the
  exact prepared change set → one-time mutation approval → checkpoint →
  apply path, and every command keeps its own approval rules. Plan
  requirements are descriptive grants of nothing.
- **Plans are immutable and bound to the contract.** A plan revision is
  never mutated in place; a changed plan is a new revision, and a plan is
  stale the moment its TaskContract revision is no longer current — stale
  plans are never silently executed.
- **Verified touchpoints require evidence.** A verified touchpoint records
  the exact inspected workspace revision handle; candidate touchpoints are
  explicitly unverified and never promoted without evidence. Paths stay
  workspace-relative and contained; reference/research namespaces are
  never editable workspace paths.
- **Full-plan execution requires explicit acceptance criteria** (at least
  two criteria, one host-verifiable) before any source mutation; plans
  never change acceptance criteria and never create a second acceptance
  system.
- **Plan-only mode is zero-effect.** `/plan` runs read-only planning and
  stops: no source modification, no mutation approval requested (none was
  prepared), zero workspace changes, zero mutation checkpoints.
- **Planning has a bounded budget** (tool rounds, per-turn calls, output
  bytes, timeout, attempts); repeated identical no-progress reads fail
  planning cleanly and never grant mutation capability.
- **Planner and reviewer streams are strict and cumulatively bounded.**
  Iterator EOF is not completion, events after `completed` fail the turn,
  duplicate call ids are rejected across an attempt, text/event/tool/id/name/
  argument/aggregate byte budgets are enforced, and JSON tool inputs are
  detached before execution. Exactly the configured number of tool rounds may
  run, followed by one final provider turn that can consume the last result.

## Development quality gates and independent review (ADR 0013)

> **Status note (fail-closed).** The quality stage lives inside the development workflow, whose change-set applier fails closed as unavailable on every platform; the stage, the reviewer plumbing, the validation executor, and the report machinery are tested internal code exercised through injected fakes, and in the shipped product no quality stage, review, or validation command runs. The Godot live-conformance suite (now part of the standalone plugin repository) verified this truthfully and always reports the live quality-stage isolation probe as skipped, never passed.

- **Deterministic gates are authoritative; the reviewer is an isolated reasoning signal.** Parser checks, LSP diagnostics, hash verification, source-integrity checks, sandbox enforcement, and test exit codes are computed by the application and can never be replaced, weakened, or reordered by a reviewer. The reviewer cannot approve, cannot execute, cannot mutate, and cannot change the blocking policy.
- **The reviewer is strictly read-only.** Its tool registry is built by `createReviewerToolRegistry` from read-only tools only (workspace inspection, Git inspection, static project inspection, API search/lookup, and the read-only LSP query tools when a session is active); write tools, `process.run`, approval controls, checkpoint mutation, undo, and the completion tool are absent by construction, the provider-change reviewer defensively refuses prepared tools even if one were registered, and the architecture check rejects reviewer-adapter imports of mutation, process, checkpoint, sandbox, and child-environment adapters.
- **The reviewer uses a fresh provider context.** A new provider instance and a brand-new conversation per review; the primary implementer's history, hidden reasoning, and continuation data are never forwarded. The review request carries only the bounded intent, final diff, evidence summary, and guidance — never credentials, approval internals, mirror host paths, or unrelated conversation history.
- **Reviewer output is untrusted data.** A strict JSON contract is validated at runtime (bounded findings and fields, safe relative paths only, malformed output rejects the whole review); output can never register tools, execute actions, or influence approvals. Deterministic finding ids are for tracking only, never security identifiers.
- **Project validation commands remain sandboxed and one-time approved.** A discovered `check`/`test`/`lint`/`typecheck` command is an untrusted executable project artifact: exact command and full repository script body are shown, one-time process approval is required per exact plan, the workspace stays read-only, network stays denied, stdin stays closed, and denial or infrastructure failure is `validation_incomplete`, never `passed`. The runners fail closed as unavailable at this stage, so no command runs and no approval is requested.
- **The quality workflow cannot alter security settings.** The quality/reviewer adapter imports no sandbox, environment, checkpoint, process, or mutation adapters (architecture-enforced); it cannot change sandbox rules, provider credentials, capability policy, or approval machinery. `quality.reviewProvider` is trusted user-level configuration referencing an existing provider profile; a missing profile fails clearly with no silent fallback and no new credential system.

## Conformance testing

The former `test:sandbox` suite ran fixed internal conformance probes against the real backend: inside-workspace reads and writes, outside-workspace write denial, denied-secret reads, denied host reads (existing regular files in representative unapproved locations outside the approved allowlist — selected independently of the deny surface), cross-run private-directory isolation, loopback, reserved private-network, and DNS network denial, Unix-socket denial, provider-secret absence, descendant-process confinement, output limits, timeout, and cancellation — plus validation-command probes under `validation-offline`: Node scripts (and direct npm CLI invocations as sandbox probes) read fixtures but cannot write the workspace (root, child, grandchild, and npm script shell all denied), cannot reach outbound or loopback network, receive no provider credentials and no `NODE_OPTIONS`, npm pre/post hooks do not run, stdin is closed, output limits terminate the process, timeout and cancellation terminate descendants that ignore normal termination, no sandbox files appear in the workspace, and sandbox-private run-directory cleanup succeeds. The probe sequence also exercises profile isolation in both directions: a broader profile's writes succeed, strict `validation-offline` executions that follow are still denied workspace writes, and a later broader request regains its own (never the strict one's) configuration. The probes use temporary directories and fake secrets only. The command makes no public internet request, never elevates, and returns nonzero when an available backend violates a required boundary. Unavailable backends and backends that cannot enforce the host-read allowlist (Windows) produce a loud skipped result, never a passing one, and probes that cannot execute (for example Unix sockets on an unsupported host) are reported as skipped, never as passed. At this stage private run-directory creation and cleanup fail closed, so the suite cannot construct verified per-run directories and every probe reports skipped loudly with that reason — skipped is never treated as passed.

## Host-read boundary

Sandboxed processes have an enforced deny-by-default host-read allowlist. The runtime's read model allows everything by default, so Siralos denies the entire host root (`/`) and re-allows only the approved surface: the current command's private run directory (with its per-run home/temp/cache), the active workspace when the exact profile allows it, the exact trusted runner executables (and their installation directories), the minimum system runtime/library paths the selected trusted runner requires, and — for requests that carry an explicit read-roots list — exactly those identity-bound paths (never an installation parent containing unrelated data). Everything else — other user profiles, shared temporary areas, other runs (previous or concurrent), mounted volumes, other drives, system configuration beyond the listed runtime paths, service data, logs, caches, and credential locations — is unreadable. No shared Siralos sandbox home/temp is ever granted to a command. Network, loopback, private-network destinations, and Unix sockets are denied for offline execution.

This is an allowlist, not a blocklist of selected directories. On **Linux and macOS** the pinned Sandbox Runtime (`0.0.70`) can express it (deny-root with re-allow); on **Windows** it cannot express a reliable allowlist (per-execution filesystem grants are unsupported, and ACL stamping cannot override inherited well-known-group read access), so Siralos reports the host-read capability as unavailable on Windows and **refuses `process.run` and Git inspection** there instead of claiming a partial boundary (Godot probes are unavailable at this stage on every platform). Live conformance probes verify unreadability of existing files in representative unapproved locations (for example `/etc`, `/opt`, `/usr/local`, `/var`, `/tmp`, `/home`, `/root`, `/mnt`, `/Library`, `/private`, `/Volumes`, `ProgramData`, other profiles, and other volumes) on every platform where the backend runs; an unexpectedly readable existing candidate fails the suite. Unsupported isolation reports unavailable and refuses execution — there is no unrestricted fallback. The Windows `bash` surface does not use this boundary at all: it is permission-only and claims no host-read isolation.

## Sandbox wrapper environment contract

Where the Sandbox Runtime wrapper runs, it returns the environment its wrapped invocation requires; Siralos merges exactly that explicit set into its minimal allowlisted child environment. `process.env` is never passed through wholesale: wrapper-only variables are added, collisions with a Siralos-controlled key resolve to the Siralos-controlled value (the wrapper can never override or introduce an alternative spelling of `HOME`, `USERPROFILE`, `TEMP`, `TMP`, or `TMPDIR` — a protected key absent from the base fails closed), wrapper variables matching the credential/proxy/Node-injection deny patterns fail closed, and Windows keys are normalized case-insensitively so `Path`/`PATH` duplicates cannot bypass filtering. The wrapper is never driven on Windows, so no wrapper environment exists there; the permission-only backend passes the plan's allowlist-built environment (including the parent's `HOME`/`USERPROFILE` and temp values) unchanged and claims no isolation.

## Recursive search bounds

`workspace.search` enforces independent global budgets over the entire traversal: directories visited, directory entries examined, regular files considered, eligible files scanned, total input bytes inspected, total output bytes, and elapsed time. Empty directories, oversized files, and non-regular entries consume traversal budget; directories are enumerated incrementally, cancellation is checked during enumeration and scanning, results stay deterministically ordered, and every truncation reports its exact reason.

## Terminal output sanitization

All terminal output — provider responses, repository filenames, Git output, checkpoint metadata, tool activity, errors, and approval information — is untrusted and passes through one final rendering boundary. The sanitizer neutralizes C0/C1 controls, ANSI CSI sequences, OSC sequences (links, title changes, clipboard writes), carriage-return and backspace rewriting, and DEL while preserving ordinary Unicode and newlines; escape sequences split across stream chunks stay inert, and dangling sequences are dropped so truncation can never leave the terminal inside an active escape sequence. Declarative UI panels render through the same boundary: every feed line, title, id echo, and error text is sanitized before it reaches a panel buffer, so a component cannot paint outside the sanitizer.

## Sandboxed development-command execution

`process.run` runs a predefined Siralos runner with structured fields — never a provider-supplied shell string, executable path, environment, network permission, writable path, or stdin. **No structured-runner command can execute at this stage: both runners — `node-script` (one `.js`/`.mjs`/`.cjs` file through the exact `process.execPath`; no provider-controlled Node flags) and `npm-script` — fail closed as unavailable.** The general `bash` surface is separate: it runs one exact approved invocation and is described under "Sandbox versus approvals" and "Platform support". `isAvailable()` returns false for both runners, and every request is refused during preparation, before any approval; `process.execute` remains `ask` under `develop-offline`, but with every runner unavailable nothing can execute. That unavailability is a deliberate ported-parity choice pinned by the frozen oracle, not a language limitation. The mechanical binding requirements for any reviewed reopening remain: the child must be bound to the approved script bytes; interpreter-reachable internals such as `process.binding` (for example `spawn_sync`) must not permit an unconstrained interpreter; the staged private copy must be protected from same-user substitution in the verify-to-launch window; and `npm run` executes whatever script body is present in the workspace `package.json` at npm's own read time, after Siralos's final revalidation. Binding the latter to the approved package bytes requires copying the broader package state (content-override binds are Linux-only internals that degrade to read-denial on macOS and are unsupported on Windows, and private-directory execution breaks the cwd-relative behavior of normal repository scripts). Because those bindings are not part of the current accepted surface, every command request is refused instead of claiming exact approval.

- Every command requires explicit one-time approval of the exact immutable plan. The approval shows the full execution boundaries (read-only workspace, denied network, minimal environment, closed stdin, timeout, output limits), the immutable-execution notice, and the digest prefix. The digest is a SHA-256 over the runner, trusted executable identity and version, script path and complete script SHA-256, arguments, working directory, effective profile, environment policy, timeout, output limits, stdin policy, and network policy.
- The approved plan may execute exactly once. Immediately before execution every precondition is revalidated (working directory, script file and hash, trusted executable identity, capability policy, sandbox availability, and the recomputed digest); any change is a `conflict` and nothing runs under an earlier approval.
- **The executed bytes are the approved bytes, and the executable boundary is exactly one self-contained file — the `node-script` design, not offered at this stage.** The design: after revalidation the script's exact bytes are copied into the current run's private directory with exclusive creation, the private copy's hash is verified against the approved hash, and the child would execute the immutable private copy — never the mutable workspace path. `node-script` is a deliberately dependency-free runner: the approved single file must be self-contained, and every code-loading mechanism is denied mechanically at runtime, not by source inspection — `import`/`import()`/ESM resolution (a process-wide resolve hook that rejects every specifier), `require`/`Module._load` (patched to throw), worker-thread code files (`Worker` shadowed), `eval`/`new Function` (`--disallow-code-generation-from-strings`), and native addons (`--no-addons`). A script that attempts to load additional code fails closed; no unapproved module ever executes. The approval digest binds the single entry file's SHA-256, and the approval notice states this boundary exactly: the script runs alone from the immutable private copy, `__dirname`/`import.meta.url` refer to that copy, `process.cwd()` stays in the workspace, and imports do not resolve through the workspace. The staged copy and bootstraps are re-verified immediately before the execution request would be returned; the residual window between that verification and the backend's spawn would lie inside the Siralos-private (0700) run directory and is documented, not claimed closed. None of this executes at this stage. The unavailability is a deliberate ported-parity choice pinned by the frozen oracle, not a language limitation. The mechanical binding requirements for any reviewed reopening still include preventing interpreter-reachable internals such as `process.binding` (e.g. `spawn_sync`) from spawning an unconstrained interpreter and protecting the staged private copy from same-user substitution in the verify-to-launch window, so `node-script` fails closed as `unavailable`, exactly like `npm-script`.
- Structured-runner commands execute only through the `SandboxBackend` under `validation-offline`; the backend must report full host-read allowlist, read-only workspace, network-denial, and process-tree confinement capability or the command does not run (fail closed). There is no host-process fallback inside that path. The Windows `bash` surface is the separately reported permission-only backend; it executes only the prepared, approved plan and claims none of those isolation properties.
- **Private run directories are unavailable at this stage.** The design — each run gets a verified Siralos-owned directory beneath `~/.siralos/runs/<workspace-fingerprint>/<run-id>/` with private `home/`, `tmp/`, `npm-cache/`, and a script cache; the runs root and every path component verified with no-follow semantics before anything is created beneath them; exclusive creation with the verified parent identity re-checked immediately before each create; the full chain re-verified canonically before use; the runs root outside the workspace; the sandboxed command granted exactly its current run directory — is NOT offered. Its unavailability is a deliberate ported-parity choice, not a claim that a language cannot implement a stronger primitive, and no corpus scenario pins this primitive directly: the frozen records pin the typed `unavailable` reported by the surfaces that depend on it. The concrete hazards that any reviewed reopening must close remain: a same-user process could substitute a verified parent between identity verification and a pathname-based create, and pathname-based cleanup could delete a substituted object. The provider performs zero filesystem operations: creation reports `unavailable` before creating anything, and cleanup reports a truthful failure while preserving anything that exists. The design becomes available when a mechanically identity-bound create/delete primitive exists.
- Output streams to the CLI as bounded decoded UTF-8 events (16 KiB per event, line-oriented rendering, terminal sequences sanitized on display). Hard limits are 1 MiB per stream, accounted on raw bytes and enforced within the crossing chunk; exceeding them terminates the process (`output-limit`). Truncation never splits a multibyte sequence. The provider receives at most 256 KiB per stream with explicit truncation markers and an omitted-bytes note. Nonzero exits are normal completed commands (`exitCode: 2`), never infrastructure failures.
- Under an enforcing backend, timeouts (default 120 s, provider-bounded to 10 minutes) and cancellation terminate the complete process tree, including descendants that ignore normal termination. The permission-only backend kills the direct shell child only and does not claim descendant termination. Cancellation removes timers and listeners, releases the execution lock, and returns the prompt.
- Commands are serialized with the same in-process lock as approved file mutations: a mutation cannot begin while a command runs and vice versa.
- Git structured status is recorded before and after execution as a verification signal. A detected workspace change marks the result `workspace_violation`, disables further command execution for the session, and instructs the user to inspect the workspace; Siralos never auto-repairs. Where an enforcing backend runs, the OS sandbox remains the security boundary; Git status is a signal, not the boundary. On Windows the approved invocation's boundary is the approval itself, and no OS sandbox boundary is claimed.
- Bounded in-memory session metadata is kept for completed commands (command id, runner, safe summary, digest, start time, duration, exit code, outcome, truncation flags); full output is never persisted.

## Godot probe security model

> **Status note (absent surface).** Engine probing is **absent from this repository**: no probe runner exists here, so no probe runs here. Any future probe surface would still have to satisfy the same binding: the backend re-opens the staged copy's pathname at spawn time and a same-user process can substitute bytes between final verification and launch (no exec-by-handle primitive). No engine profile can be produced, `godot.inspect_engine` cannot return a profile, `/godot-installations` lists unprofiled candidates with the reason, and `--godot-doctor` exits nonzero (no valid engine). The engine-profile cache does not exist in this repository: nothing is initialized, created, read, or written, and the doctor reports it disabled, because the frozen-oracle parity decision keeps cache storage closed until a reviewed amendment proves a directory-relative or handle-relative write bound to a verified parent object — the earlier storage implementation was removed rather than retained as an unsafe surface. The profile and rules below document the design for a future mechanically identity-bound launch primitive; probes fail closed rather than running under a weaker model. Siralos does not open, import, execute, or run a Godot project at this stage. The recovery-mode project-probe surface (ADR 0009: `godot.probe_project`, `/godot-probe`, `/godot-probe-status`) restores the contracts, bounded static preparation (authored-file manifest, risk digest, workspace-integrity baseline), a one-time approval protocol with expiring single-use prepared probes, diagnostics, and truthful reporting — but execution fails closed as unavailable on every platform: the disposable mirror and the recovery runner perform zero filesystem operations and never spawn, by the deliberate frozen-oracle ported-parity decision, until a reviewed amendment proves the identity bindings the invariants require (exec-by-handle launch, parent-bound directory-relative create, delete-by-handle cleanup), so the exact approved engine identity cannot be launched, the mirror cannot be guaranteed to contain exactly the approved bytes, and cleanup could delete a substituted object. No approval is requested when execution is unavailable; nothing is ever created or deleted; the live isolation conformance probe is reported skipped, never passed.

Godot engine probing reuses the existing sandbox boundary through the internal `godot-probe-offline` profile:

- **Fixed arguments only.** The probe adapter constructs every probe argument tuple through one narrow `fixedProbeArguments` constructor private to the adapter: exactly `--version`, `--help`, and `--dump-extension-api` — never `--path`/`--upwards`/`--import`/`--scene`/`--script`/`--editor`. There is no project path, no project working directory, and no provider-supplied argument; the provider can never select an executable or pass arguments. The architecture check mirrors this boundary structurally plus regex/text checks: non-fixed `--` tokens, concatenated construction, imported argument arrays, and construction outside the fixed runner are rejected in probe invocation code (a developer guardrail, not an OS security boundary; the runtime boundary is the private constructor).
- **Executable identity binding.** Every probe recomputes the complete bounded SHA-256 of the canonical executable path and re-verifies a regular non-link file and unchanged canonical identity before running; size+mtime are never treated as identity. Execution binds to the verified bytes: the probe stages a private executable copy inside its run directory (exclusive creation, size-bounded, verified copy hash, executable mode), and only the verified private copy is executed — never the mutable configured path — so a same-size replacement with a restored mtime, a replacement between hash and spawn, or a symlink/junction target substitution can never execute under an old fingerprint. Cache hits revalidate the same full SHA-256 before a cached profile is served.
- **Project independence.** Probes run without a project and are identical for every workspace; nothing project-derived influences the probe command. Project files are untrusted data and can never select an executable. The workspace path appears nowhere in probe requests — not in the executable, arguments, working directory, environment, or sandbox configuration — and the `godot-probe-offline` profile excludes the workspace from readable roots; the request's explicit read-roots list grants only the exact required identity (the private copy inside the run directory), never an installation parent containing unrelated data.
- **Sandbox gating requires the host-read boundary.** Probes run only when the backend reports available with every restriction — host-read, write, network, and process-tree — and fail closed otherwise; on Windows the backend never reports generally available (setup and host-read capability are separate conditions: setup can be complete while host-read enforcement is unavailable), so probes are refused there.
- **Private probe directories.** Probes run from a Siralos-private run directory under `~/.siralos/runs` with per-run home/temp. The API dump lands in the run temp and is deleted after parsing; `--dump-extension-api` counts as verified success only when the sandbox result is completed, the exit code is exactly zero, the expected dump exists as a regular non-link file within the size bound, parsing succeeds, the fingerprint is over the exact raw dump bytes, and cleanup is recorded truthfully — a nonzero exit with a valid-looking dump is never success. Exactly `extension_api.json` is expected; unexpected files are ignored and never trusted. Cancellation kills the Godot process tree, removes run directories and partial dumps, and caches nothing.
- **Network denied.** The `godot-probe-offline` profile denies outbound network; probes cannot reach the internet.
- **Credential absence.** Probe environments carry no provider or project credentials; the child environment comes from the same allowlisted builder as command execution.
- **Workspace containment.** Probe working directories are Siralos-owned run directories, never the workspace; the workspace is neither writable nor readable during probing (excluded from the profile's readable roots), and executables inside the project workspace are rejected by default.
- **Fail closed.** If the sandbox backend is unavailable or cannot enforce the profile, the probe does not run — no host-process fallback, no weakened profile, no unrestricted backend.
- **Untrusted project files.** `project.godot`, plugin descriptors, and scanned sources are parsed statically, bounded, and never evaluated or executed; they can never influence probe invocation.
- **Provider-visible safe subset.** Provider-visible results use installation ids and executable fingerprints. Absolute paths, raw help output, and complete API dumps never enter provider context; only bounded normalized metadata is kept, and the complete dump is never persisted.
- **Cache privacy (design note).** The intended engine-profile cache at `~/.siralos/godot/engine-profiles` would store only bounded normalized data — never credentials, complete dumps, project files, or absolute project paths — keyed by executable SHA-256 and validated by recomputing the executable's full SHA-256 before a hit is served (never size+mtime). At this stage the cache is an explicitly unavailable no-op (see the status note): nothing is stored, read, created, or removed, and the doctor reports it disabled. Discovery re-collects candidates and re-validates identities on every call, so candidate additions, removals, and content changes are visible within a session.
- **No approval for fixed probes.** `godot.inspect` is `allow` in every built-in policy and requires no one-time approval because probes are fixed, project-independent, read-only, and offline; explicit executable paths are user configuration, not provider input.
- **The CLI never runs Godot.** No Godot probe adapter exists in this repository; any future invocation would go through the sandbox backend. Providers never run Godot.

## Why the structured runners remain deferred

The structured `node-script` and `npm-script` runners are defined but fail closed as unavailable. That outcome is a deliberate ported-parity choice pinned by the frozen oracle, not a language limitation. Reopening either runner requires a reviewed oracle amendment and mechanical proof of the binding described above; interpreter reachability and verify-to-launch substitution are specific gaps in that future proof, not the rationale for the frozen unavailability. The general `bash` tool is a different surface and is offered: it runs one exact approved invocation, and on Windows it is permission-only with the launching account's access and no isolation claimed. No package installation, interactive stdin, background-process, or remote-execution surface exists by name; an approved shell command can perform those actions itself, which is exactly why approval is the authority.

## Rust candidate security posture (Stage 3R, ADR 0032)

The Rust candidate implementation inherits the security contract of this
document. Its foundation additionally enforces, mechanically:

- **Unsafe Rust is forbidden, with two accepted exceptions.** The workspace lint
  (`unsafe_code = "forbid"`) and the architecture check
  (`npm run check:rust`) reject `unsafe` code. `siralos-adapters` restates the
  workspace lint table with `unsafe_code = "deny"`, and exactly two Windows-only
  files may carry `#[allow(unsafe_code)]`: `workspace/handle_dir.rs` for the
  `GetFileInformationByHandleEx` enumeration call, and the Windows-test-gated
  `workspace/handle_mutation.rs` for the ordinary `FileRenameInformation` and
  `FileLinkInformation` rename/link primitives with replacement disabled — see
  [ADR 0041](docs/adr/0041-adapter-scoped-unsafe-waiver.md). The check enforces
  the crate, the value, the exact paths, the Windows gate, a `SAFETY:` note per
  unsafe block, and that no other crate weakens the workspace posture. The
  product scoped Edit route remains unavailable pending Host path-grant,
  exact-approval, checkpoint, and recovery integration. Any further exception
  requires an evidenced requirement and the isolation/
  documentation/testing/benchmarking protocol in
  `docs/development/RUST_STYLE.md`.
- **No UTF-8 assumption for filesystem identity.** Paths stay in
  `Path`/`PathBuf`/`OsStr`/`OsString`; lossy conversion is never used
  for authoritative identity, revision, security, comparison, or
  mutation logic.
- **Deterministic host decisions.** Authoritative decisions never depend
  on unordered iteration, wall-clock time without an injected clock,
  uncontrolled randomness, process scheduling, filesystem enumeration
  order, or thread completion order.
- **Capability enforcement stays explicit.** Authorization is never
  encoded in comments, naming, instructions, or assumed call ordering;
  lower-trust layers cannot acquire authority through generic helper
  APIs, and security-sensitive methods make the authority boundary
  visible.
- **Debug output does not leak secrets.** `Debug` implementations never
  expose credentials or full sensitive workspace contents.
- **No Godot in core.** `siralos-core` is domain-neutral; Godot capability
  lives in the external owner-managed module, with no installation,
  enablement, detection, or acquisition surface in this repository.

## Why full-access mode does not exist yet

No legitimate current use case justifies an unrestricted profile. It would defeat the security boundary this document describes, and it is deliberately not implemented.
