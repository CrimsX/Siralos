---
id: ADR-0047
status: accepted
domains: [architecture, security, product, context]
paths:
  - crates/siralos-core/src/tool/session.rs
  - crates/siralos-core/src/tool/approval.rs
  - crates/siralos-core/src/tool/failure.rs
  - crates/siralos-core/src/tool/permission.rs
  - crates/siralos-adapters/src/threads.rs
  - crates/siralos-adapters/src/replay_store.rs
  - crates/siralos-cli/src/session_worker.rs
  - crates/siralos-cli/src/interactive/session.rs
  - crates/siralos-cli/src/interactive/stdio.rs
  - crates/siralos-cli/src/interactive/tui_loop.rs
  - crates/siralos-cli/src/interactive/worker.rs
  - crates/siralos-cli/src/interactive/commands.rs
  - crates/siralos-cli/src/interactive/thread_tests.rs
  - docs/development/THREADS.md
  - SECURITY.md
  - ROADMAP.md
  - CHANGELOG.md
supersedes: []
---

# ADR 0047 - Durable Conversation Threads

- Status: accepted (owner decision, 2026-12-17)
- Date: 2026-12-17
- Related: [ADR 0036](0036-lean-product-composition-and-extension-model.md),
  [ADR 0038](0038-default-mutable-execution-tools.md),
  [ADR 0045](0045-remove-profiles-and-fix-the-execution-posture.md),
  [THREADS.md](../development/THREADS.md), [SECURITY.md](../../SECURITY.md)
- Supersedes, in this bounded case: the AGENTS.md rule that no persistence may
  be added outside planned milestones, and the reading of SECURITY.md that no
  tool result may ever be persisted. Raw command output is still never
  persisted; only the bounded, typed, model-visible `ToolExecutionResult` the
  provider already saw may persist inside a conversation thread.

## Context

Every interactive session starts with an empty provider-visible conversation
today. Quitting discards the authoritative history held by
`SiralosApplication.history`, even though the Host already owns that history
and the provider has already seen it. A user who returns to the same workspace
must retype context, and the previous typed tool results cannot be carried
forward as provider data.

Persisting a conversation is security-relevant. A saved file could leak
credentials, raw command output, local paths, or endpoints; a restored file
could be mistaken for authority, approval, or a grant. A later binary could
misread or delete a newer layout. A concurrent process could overwrite a live
conversation. On 2026-12-17 the owner approved a narrow first slice that stores
only the exact provider-visible conversation, keeps it private and bounded, and
restores it as untrusted conversation data with no authority of its own.

## Decision

### 1. One thread is the exact provider-visible conversation

A thread stores exactly the `ConversationItem` values held in
`SiralosApplication.history`: `UserMessage`, `AssistantMessage`,
`AssistantToolCall` (with present or omitted tool input preserved), and
`ToolResult` with the bounded typed `ToolExecutionResult`. It stores nothing
else from the session: no system or personal prompts, tool definitions or
schemas, skill bodies, projections, token or cost metrics, streaming chunks,
raw provider request or response bodies, hidden reasoning, provider error
bodies, approval prompts or verdicts, failure ledger, checkpoint data, UI
notices, credentials, endpoints, or raw metadata paths. Raw command output never
persists; only the bounded model-visible execution result the provider saw does.
Absolute paths inside message content may persist because the provider saw
them, while host metadata and notices stay path-free. Display is sanitized at
the terminal boundary, not before saving, so the saved conversation keeps
fidelity.

### 2. Location, binding, and privacy

Files live under the trusted state root:

```text
<state>/threads/v1/<workspace-fingerprint>/<authority-fingerprint>/
  active.json
  <thread-id>.json
  <thread-id>.claim
  quarantine/
```

`workspace-fingerprint` reuses the canonical-workspace SHA-256 of the checkpoint
store; no raw path appears in a file name or metadata. `authority-fingerprint`
is a domain-tagged SHA-256 over the effective session authority: unscoped vs
scoped, the capability permission rules, the Read policy root and explicit
rules, and the edit grant. It is a binding, never a grant. The
`provider-route-fingerprint` stored in the thread document is a domain-tagged
SHA-256 over the provider id and effective endpoint, never the raw endpoint or
credentials. The model is not part of that binding and may change.
A live `/reload` endpoint change rebinds subsequent saves to the live route,
so content generated under a new endpoint is never stamped with the old route.

The store root must not resolve inside the canonical workspace, and every store
path component rejects symbolic links, junctions, and other reparse points.
Files are unencrypted private host files: on Unix directories are `0700` and
files `0600`; on Windows they inherit the user-profile ACL, and mode bits are
not an ACL. The `v1` version directory shields older binaries from newer
layouts.

### 3. Strict format and version shield

Schema 1 thread documents have kind `siralos-conversation-thread`, a maximum
size of 8 MiB, and strict bounded JSON: duplicate object keys anywhere, unknown
fields, unknown item variants, and unknown result variants are rejected.
`active.json` is a strict bounded pointer (schema, kind, thread id; kind
`siralos-conversation-thread-active`). Claims are strict bounded documents
(schema, kind, thread id, owner PID, random nonce; kind
`siralos-conversation-thread-claim`). The adapter owns DTOs that map explicitly
to and from core types; core conversation types gain no serde derives. Omitted
tool-call input stays omitted on disk, distinct from a present JSON `null`.

Load validates the application's own logical limits (at most 256 history items
and 1 MiB of serialized history) and the core transcript-pairing validator
before seeding. Corrupt or oversized known-schema files are quarantined by
atomic rename under a private `quarantine/` directory and never deleted; if the
rename fails the file is left in place and a fresh conversation starts. Unknown
or newer-schema files are left in place and never resumed. Corrupt, unsupported,
or claimed active state never falls back to an older thread; a fresh
conversation starts. `active.json` is the only resume source.

### 4. One live writer and compare-and-swap saves

A claim file is created atomically with `create_new` before resuming a thread.
If a valid claim names a live or unverifiable owner, the thread is not resumed
and a fresh conversation starts. If the owner is provably dead, that exact
claim (re-read byte-for-byte before removal) is removed and creation is retried
once. Invalid or unreadable claims are never automatically deleted. Parallel-ID
reuse conservatively looks live and blocks resume. Claims are advisory, not an
OS lock; a same-user process can still race the claim and the final rename.

Save runs once per settled turn after the terminal event restores application
history, in both the TUI worker path and the stdio loop. Saves use the existing
staged atomic compare-and-swap: replace a thread file only when the previous
file digest still matches the observed digest, or commit-if-absent for a new
thread. A conflict or write failure does not overwrite the previous snapshot,
emits a path-free notice, and lets the in-memory conversation continue.

Every snapshot is scanned with the repository's credential-shape scanner. A
match refuses the whole save without redacting or overwriting the previous
snapshot, emits a path-free notice, and leaves the in-memory session running.

### 5. Retention

Retention keeps at most 64 thread files and 64 MiB aggregate per workspace and
authority. When creating a new thread (or growing a snapshot) over either bound,
the oldest unclaimed valid threads are evicted deterministically by creation
time and then thread id. Never evicted: the current thread, a claimed thread, an
unsupported/newer-schema file, or an unread invalid file. If only protected
files remain over quota, the new save is refused with a path-free notice.
Opening and quitting with no saved turn creates no empty thread except `/new`.

### 6. Restore is conversation data, never authority

Load happens at ordinary unscoped session composition: when the active thread
exists for the same workspace, authority, and provider route and its claim can
be taken, the Host seeds `SiralosApplication.history` before the first prompt.
The UI transcript is restored read-only through the terminal sanitizer; there
is no event replay, no automatic provider request, and no tool re-execution.
Seeded history is untrusted conversation data. The current system prompt, tool
definitions, skill state, and policy are rebuilt fresh, approvals start empty,
and no approval, grant, or checkpoint is restored.

### 7. `/new` and the first-slice scope

`/new` joins the shared command vocabulary and both terminal frontends. It is
processed only while idle: it clears the Host-owned conversation state (history,
pending one-time approvals, and the failure ledger) while keeping permissions,
provider, model, and checkpoints, and moves the active pointer to a new thread
so quitting does not resurrect the old one. If the pointer cannot be moved
safely (a compare-and-swap conflict or write failure), the switch is refused and
the conversation is kept. A pointer in an unsupported or unreadable state is
left untouched and never overwritten; the in-memory switch is still allowed
because that pointer cannot resume an older thread, and the new thread will not
auto-resume until a valid pointer exists.

This first slice persists only unscoped TUI/stdio sessions. Scoped sessions,
`/permissions` and `--permissions`, and the desktop app never load or save
threads; restarting `/permissions` starts fresh. Headless, `--print`, evaluation,
the differential harness, and self-update health probes never read or save
threads. Explicitly deferred: the desktop frontend, scoped-session threads,
thread pickers, `/threads`, `/resume`, titles, search, delete, and export.

## Consequences

- Returning to an unscoped interactive session in the same workspace, authority,
  and provider route resumes the last active conversation, while system prompts,
  tools, policy, approvals, and checkpoints remain fresh.
- Users get one bounded private thread store with disclosed residual risk:
  claims are advisory rather than an OS lock, PID reuse conservatively blocks
  resume, and the staged-write check-then-rename residual is unchanged.
- Older binaries and unknown future layouts are left in place rather than
  deleted or migrated.
- Memory, display, and authority remain separate: restored lines are
  display-only sanitized text and seeded items are provider-visible data with no
  capability or approval effect.
- The first slice adds no desktop UI, thread picker, scoped persistence,
  search, titles, deletion, or export surface.
