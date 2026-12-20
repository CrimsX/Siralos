# Conversation threads

Durable conversation threads keep the exact provider-visible conversation for
ordinary unscoped interactive sessions ([ADR 0047](../adr/0047-conversation-thread-persistence.md)).
This document is the storage and format reference; the security contract lives
in [SECURITY.md](../../SECURITY.md).

## What is stored

A thread contains only the authoritative `SiralosApplication.history` items:

- user messages;
- committed assistant messages;
- assistant tool calls, including whether the tool input was present (any JSON
  value, including `null`) or omitted;
- paired tool results with the bounded typed `ToolExecutionResult` the provider
  already saw.

The thread document also carries the thread id, creation/update timestamps, and
opaque binding fingerprints. It never contains system or personal prompts, tool
definitions or schemas, skill bodies, projections, token/cost metrics, streaming
chunks, raw provider request/response bodies, hidden reasoning, provider error
bodies, approval prompts or verdicts, the failure ledger, checkpoints, UI
notices, credentials, endpoints, or raw paths in metadata. Raw command output is
never persisted; only the bounded model-visible result is. Absolute paths inside
message content may persist because the provider saw them; host metadata and
notices stay path-free.

## Location and permissions

Files live under the trusted state root, outside every workspace:

```text
<state>/threads/v1/<workspace-fingerprint>/<authority-fingerprint>/
  active.json
  <thread-id>.json
  <thread-id>.claim
  quarantine/
```

- `workspace-fingerprint` is the canonical-workspace fingerprint from the
  checkpoint store: the existing SHA-256 for Unix path bytes and valid-Unicode
  Windows paths, and on Windows a domain-separated SHA-256 over exact UTF-16
  code units for a path that is not valid Unicode. Version 1 directories for
  non-Unicode Windows paths created under the old lossy hash are left in
  place, not migrated or deleted; new checkpoints and threads for such a
  workspace use its version 2 fingerprint.
- `authority-fingerprint` is a domain-tagged SHA-256 over the effective session
  authority: unscoped vs scoped, capability permission rules, Read policy root
  and rules, and the edit grant. It is a binding, never a grant.
- `provider-route-fingerprint` (inside the thread document) is a domain-tagged
  SHA-256 over the provider id and effective endpoint; the model may change
  without changing the binding. Raw endpoints and credentials are never stored.
  A live `/reload` endpoint change rebinds subsequent saves to the live route;
  earlier saved files keep their old route and are not resumed under the new one.
- The `v1` version directory shields older binaries from newer layouts.

On Unix, store directories are private `0700` and files are `0600`. On Windows,
files inherit the user-profile ACL; mode bits are not an ACL. The store must not
resolve inside the canonical workspace, and every store path component rejects
symbolic links, junctions, and other reparse points.

## Thread document (schema 1)

Strict bounded JSON, maximum 8 MiB per thread file, duplicate object keys
rejected anywhere, unknown fields and unknown variants rejected:

```json
{
  "schema": 1,
  "kind": "siralos-conversation-thread",
  "thread_id": "th_<32 lowercase hex>",
  "created_at_ms": 1760000000000,
  "updated_at_ms": 1760000000100,
  "workspace_fingerprint": "<64 lowercase hex>",
  "authority_fingerprint": "<64 lowercase hex>",
  "provider_route_fingerprint": "<64 lowercase hex>",
  "items": [
    { "type": "user_message", "content": "hello" },
    { "type": "assistant_message", "content": "hi" },
    {
      "type": "assistant_tool_call",
      "call_id": "c1",
      "tool_name": "read",
      "input": { "path": "notes.txt" }
    },
    {
      "type": "tool_result",
      "call_id": "c1",
      "tool_name": "read",
      "result": { "status": "success", "output": {}, "summary": "read notes" }
    }
  ]
}
```

An omitted tool input is serialized by omitting the `input` key entirely; a
present JSON `null` keeps `"input": null`. Failure results use
`{"status": "<status>", "message": "..."}` with one of `invalid_input`,
`denied`, `conflict`, `failed`, `cancelled`, `timed_out`, `output_limit`,
`sandbox_denied`, `sandbox_unavailable`, `workspace_violation`, or `unavailable`.
Load validates the application's logical limits (at most 256 items and 1 MiB of
serialized history) and the core transcript-pairing validator before seeding.
Unknown schema versions are left in place and never resumed.

`active.json` is a strict bounded pointer (`schema`, `kind`, `thread_id`; kind
`siralos-conversation-thread-active`). `<thread-id>.claim` is a strict bounded
claim (`schema`, `kind`, `thread_id`, `owner_pid`, `nonce`; kind
`siralos-conversation-thread-claim`).

## Load, save, and retention

- Load happens only for ordinary unscoped TUI/stdio sessions. It seeds the
  host-owned history and restores the UI transcript read-only through the
  terminal sanitizer; there is no event replay, no automatic provider request,
  and no tool re-execution. System prompts, tools, policy, approvals, grants,
  and checkpoints are rebuilt fresh.
- A claim is created atomically (`create_new`) before resuming a thread. A live
  or unverifiable owner blocks resume and starts a new thread. A provably dead
  owner's exact stale claim is removed and creation is retried once. Invalid or
  unreadable claims are never automatically deleted. Parallel-ID reuse is
  conservatively treated as live, and claims are not an OS lock.
- Save runs once per settled turn after the terminal event restores history and
  uses the staged atomic compare-and-swap: replace only when the previous file
  digest still matches the observed digest, or commit-if-absent for a new
  thread. A conflict or write failure never overwrites the previous snapshot and
  emits a path-free notice. A credential-shaped snapshot is refused whole.
- Corrupt or oversized known-schema files are atomically moved to `quarantine/`
  (never deleted) and a fresh conversation starts; if the move fails the file
  stays in place. Unsupported/newer-schema files stay in place and are never
  resumed.
- Retention keeps at most 64 thread files and 64 MiB per workspace and authority.
  When a new snapshot exceeds either bound, the oldest unclaimed valid threads
  (by creation time, then id) are evicted deterministically. The current thread,
  claimed threads, unsupported/newer-schema files, and unread invalid files are
  never evicted; if only protected files remain over quota, the save is refused
  with a path-free notice.

A `/self-rebuild` restart saves the active conversation snapshot with the live
provider route before the worker stops (the `FlushThread` command), releases
the claim on shutdown, and the replacement process auto-resumes the same
thread as any unscoped session. Scoped sessions refuse `/self-rebuild` and
still never read or save threads.

## `/new` and scope

`/new` is processed only while idle. It clears the host-owned conversation state
(history, pending one-time approvals, failure ledger) while keeping permissions,
provider, model, and checkpoints, and moves `active.json` to a new thread so
quitting does not resurrect the old one. Opening and quitting without a saved
turn creates no empty thread.

This first slice covers only unscoped TUI/stdio (including `--stdio`). Scoped
sessions, `/permissions`/`--permissions`, and the desktop app never load or save
threads. Headless, `--print`, evaluation, the harness, and self-update health
probes never read or save threads. Thread pickers, `/threads`, `/resume`, titles,
search, delete, and export are deferred. The staged-write residual (a same-user
substitution between the final digest check and rename) and the advisory claim
residual are unchanged and disclosed.
