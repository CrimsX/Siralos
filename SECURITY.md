# Security

Siralos treats model output and all external content as untrusted. Capability
comes from the host session, not from prompts, files, skills, or tools.

## Execution boundary

During this refactor the host supports workspace tools plus the permission-only
`bash` runner. There is no filesystem, network, or process-tree isolation around
an executed shell command: an approved command (or an Auto-mode command) runs
with the launching account's access. The runner bounds output, applies a
wall-clock timeout, and kills the direct shell child on timeout or cancellation.
The plugin host likewise starts trusted local plugin executables as child
processes with the launching account's access; they are not sandboxed.

In the default permission mode the workspace tools enforce canonical-root
containment, bounded reads and listings, and protected write targets.
Full-access mode intentionally removes those file-tool gates. Deletion is not
available as a tool. Bash is not confined by the workspace whitelist in any
mode.

## Permissions and approvals

The default permission mode begins with the whole workspace readable and
writable. The positive whitelist narrows read and write coverage; write entries
imply read entries. Workspace tools enforce the whitelist and the session
PreToolUse chain denies a forbidden path before any approval prompt or effect.
Encoded path spelling, traversal, and symlink escape are rejected by the shared
workspace resolver.

There is no per-capability allow/ask/deny policy table. Tools are visible unless
an exact-name projection filter excludes them, and approval is requested only
for tools that opt in with a reviewable action; hook `ask` can also force
review.

Manual approval mode requires one host approval per reviewable action. The
approval binds the exact input/action digest, is single-use, and is rechecked
before execution. Auto mode runs the prepared action only after its exact
binding and recheck. A hook `ask` forces manual review even in Auto, and
noninteractive `ask` denies. Hook `deny` is final. A manual denial may carry
optional bounded operator feedback; it is returned as untrusted, model-facing
tool text, is never an approval, and grants no authority.

Built-in `read` records a session-local content baseline (canonical path plus
file digest) that `edit` requires for existing files. A missing or stale
baseline refuses the edit until the file is read again; successful writes and
edits refresh it, and `/new`/`/clear` discard it. The baseline is in-memory
staleness state, not containment or authority, is not saved with threads, and
does not survive a restart.

Full-access mode is selected explicitly with `/permissions full-access` or
`--full-access`. It is host-wide: the whitelist is ignored, and `list`,
`read`, `search`, `write`, and `edit` can reach any absolute host path or
workspace-escaping relative path the launching account can access. Exclusion
and protected-path checks are bypassed, so protected control files,
credential-bearing project files, and files under excluded directories such as
`.git` and `.siralos` become readable and writable through those tools. The
workspace defaults are unchanged when full access is not selected. Switching
back to default mode restores the previous whitelist and workspace gates.

Approval mode and trusted PreToolUse hooks still gate full-access calls. A
manual approval is bound to the exact action; Auto still denies when a hook
asks or denies. Targets outside the workspace are reported to the model and in
undo prompts as normalized absolute host paths. Full-access mutations record
undo entries; `/undo` may restore a recorded full-access target when its exact
after digest still matches, even after returning to default mode. Treat
full-access mode as granting the model the launching account's file access.

## Plugins

Plugins are trusted local code, not a sandbox boundary. Global plugin
folders under `~/.siralos/plugins` auto-load at session startup. Workspace
folders under `<workspace>/plugins` are listed by `/plugins` but load only when
the user explicitly passes `--enable-plugin <name>`; there is no automatic
download or remote installation. Each folder has a strict bounded
`plugin.toml` and an executable that must stay inside that folder; symlink
entries and links are refused.

The host launches the plugin executable in its folder with the same
credential-free child environment allowlist used for commands (no provider
credentials), discards its stderr, and speaks newline-delimited JSON-RPC 2.0 on
stdin/stdout. Lines are bounded to 1 MiB, startup handshakes to 5 seconds, and
tool calls to 30 seconds. A timeout, cancellation, spawn failure, protocol
violation, or oversized reply terminates the plugin process. Plugin
descriptions, outputs, summaries, and errors are bounded before display; plugin
tool calls are reviewable actions and require approval like other mutating
tools. Tool stdout is untrusted data subject to the same terminal sanitizer and
evidence projection as other tool output.

Optional plugin prompt guidance is bounded: at most 16 segments and 64 KiB of
total body text per plugin, at most 128 bytes per single-line title, and at
most 32 segments and 64 KiB in aggregate across loaded plugins. Guidance is
namespaced and appended to stable system instructions; it is advisory only and
grants no authority. Plugins without a `guidance/list` method are accepted
with no guidance, while malformed or oversized guidance refuses startup.

Optional plugin context segments are bounded identically: at most 16 segments
and 64 KiB of total body text per plugin, 128 bytes per title, and at most 32
segments and 64 KiB in aggregate. Context segments map only to the contextual
or volatile stability layers, are included in the bounded provider system
context, are advisory only, and grant no authority.
Malformed or oversized context refuses startup; plugins without a
`context/list` method are accepted with no context.

Plugins may advertise at most 8 PreToolUse hooks each and 32 across all loaded
plugins. Plugin hooks run after the workspace whitelist and configured hooks,
receive the exact tool name and input, and return only `allow`, `ask`, or
`deny`. Their decisions combine to the most restrictive outcome and can never
grant authority. Any transport failure, timeout, cancellation, malformed
reply, invalid decision, or hook error denies the call; hook invocation is
bounded to 5 seconds and cancellation terminates the plugin process.

The optional `siralos-plugin-mcp` bridge is itself a trusted plugin executable.
Its local `mcp.json` is user-installed configuration (64 KiB bound, strict
unknown-field refusal): it starts local stdio server commands with arguments
and explicit per-server environment additions, then forwards tools as ordinary
plugin tools. The bridge inherits only the host's credential-free allowlisted
plugin environment; configured MCP servers receive that environment plus the
user's explicit `env` entries, and the host still controls all approvals,
permissions, cancellation, and error display. Only stdio JSON-RPC and
initialize/tools-list/tools-call are supported; MCP HTTP/SSE, OAuth, resources,
prompts, sampling, roots, and server-initiated requests are not. Server
catalogs are bounded to 32 exposed tools, each response waits at most 10
seconds, lines to 1 MiB, and tool outputs to 256 KiB. MCP code and MCP servers
are trusted local processes, not sandboxed extensions.

Plugins may advertise at most 8 background services each and 32 across all
loaded plugins. The host starts every advertised service during plugin startup;
a service-start error refuses the session. Services run as trusted local code
inside the plugin process with the launching account's access and the
allowlisted child environment, and they stop when that process terminates.
`/rebuild` loads a fresh plugin set and starts its services before swapping the
live plugin tools, guidance/context, hooks, and plugin-provider behavior. A
failed load or incompatible provider catalog leaves the previous plugin set
active. Old plugin processes are then dropped, stopping their services. Rebuild
refuses while a response is active.

Plugins may advertise bounded model provider routes (at most 4 per plugin, 32
models each). A trusted user configuration can explicitly select a plugin
provider id as the session route; reserved builtin provider ids are refused.
Requests to `providers/complete` carry provider-visible conversation items,
tool definitions, and system context to the trusted local plugin process; no
provider credentials are injected, and credential or endpoint settings on a
plugin provider route are rejected. Model selection is limited to advertised
model ids. Replies, tool calls, and text are bounded before becoming native
provider events. On `/rebuild`, an active plugin provider refreshes in place
only when the same provider id remains and any explicitly selected model is
still advertised; otherwise rebuild is refused and the old provider stays
active.

## PreToolUse hooks

Hooks come only from trusted user configuration. Each command is an executable
argv (no shell string) with bounded argv size and count. It receives one bounded
JSON payload on stdin and may return exactly `allow`, `ask`, or `deny` after a
zero exit. Invalid output, non-zero exit, spawn failure, timeout, cancellation,
and oversize streams fail closed as deny. Hooks cannot rewrite tool input.

## Protected data

- Provider credentials live only in trusted user configuration and are redacted
  from display and diagnostics. A child command does not receive them from
  Siralos, and neither does a plugin.
- Default-mode workspace reads exclude protected credential and control paths,
  and default-mode writes refuse protected behavioral configuration and secret
  paths. Full-access mode bypasses these protections by design, including for
  `AGENTS.md`, `siralos.toml`, `.siralos`, `.git`, `.env`, SSH keys, and
  other credential-shaped names. Session mode changes are only in memory.
- The terminal sanitizer is the single output boundary for model text and
  diagnostics.
- Undo entries live outside the workspace under the state directory and carry
  exact before/after digests. Full-access entries may record a protected or
  absolute host target path in that private metadata. Restores use atomic
  compare-and-swap checks; legacy checkpoint directories are never modified.
- Conversation threads store only provider-visible history. They restore no
  grants, approvals, or filesystem authority and use last-writer-wins saves.
- `/sessions` exposes bounded thread ids, timestamps, item counts, and the
  active marker, never store paths or conversation content. `/resume <id>`
  validates the id and transcript, moves the active pointer, and seeds only
  provider-visible history while idle; it clears read baselines, nested-guidance
  dedupe, compaction, failure, and round state. `/rewind <turns>` removes only
  complete conversation turns (1-32 inside the command); file contents and undo
  entries remain untouched, and the rewound snapshot is saved for the current
  thread.
- `/compact` sends the provider the same projected context as a normal request
  and stores only its bounded text reply as an untrusted, non-authoritative
  HostReminder for that session. The summary call offers no tools, is never
  written to raw history or saved threads, and cannot grant approvals. A
  cancelled or failed summary leaves the previous provider view intact.
- `/init` drafts root `AGENTS.md` in a fresh provider conversation with only
  default-mode workspace-contained `list`/`read`/`search` tools, no live
  history, personal or project guidance, skills, plugins, hooks, session
  whitelist, or FullAccess widening, and at most eight tool rounds. Existing
  protected `AGENTS.md` content is refused by the default read rule and is
  never sent. The host normalizes and sanitizes the bounded draft (64 KiB and
  900 lines) before showing the complete text, and the worker writes only
  after an explicit frontend confirmation of that preview id. Confirmation
  is required in every permission mode, including FullAccess. It re-observes
  root `AGENTS.md`, refuses symlinks, special files, and changed absence or
  content, stages the hardcoded root name with the shared atomic writer,
  commits after its advisory compare-and-swap check and atomic rename (the
  writer's documented residual check-to-rename race applies), and verifies the
  bytes. Failure exposes no
  partial target and leaves the previous file intact. This host-only path is
  unreachable from model tools or plugins and creates no undo entry; decline,
  Esc, cancellation, and provider failure write nothing.
- Skills and prompts are bounded declarative guidance only. They cannot grant
  capability.
- Nested `AGENTS.md` files discovered after successful workspace reads are
  untrusted advisory reminders, not authority. Discovery follows only
  workspace-relative target ancestors, skips protected control paths and
  absolute paths, accepts bounded regular non-link files contained by the
  workspace, and caps depth, file count, and aggregate bytes. It is
  deduplicated per conversation, never fails the read, and is cleared by
  `/new`, `/clear`, or a successful `/compact`.
- Headless `--stream` emits accepted tool-loop events as NDJSON display data:
  model text, reasoning, tool names, bounded tool display inputs, summaries,
  and failures. Fields are sanitized and bounded, protocol stdout stays
  machine-only, and startup notices go to stderr. These events are untrusted
  observations, never authority or evidence of execution beyond what the
  final outcome and exit status report.
- HTTP provider retries replay the identical serialized request only for
  bounded transient failures before a usable response or stream event exists.
  Non-retryable statuses, certificate/client-build failures, and failures after
  stream content starts are terminal. Waits are capped and cancellation-aware;
  no retry adds tool effects, approvals, or persisted retry records, and the
  retry budget is always three.

## Known boundaries

- No OS sandbox or network isolation exists; approved commands are trusted to
  act as the user.
- Full-access mode has no containment or protected-path boundary; grant it only
  when host-wide model file access is intended.
- The plugin host implements tools, stable prompt guidance,
  contextual/volatile context contributions, PreToolUse hooks, services, and
  plugin providers. Plugins do not add commands, UI, or app/thing-kind surfaces.
