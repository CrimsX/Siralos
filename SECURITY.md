# Security

Siralos treats model output and all external content as untrusted. Capability
comes from the host session, not from prompts, files, skills, or tools.

## Execution boundary

During this refactor the host supports workspace tools plus the permission-only
`bash` runner. There is no filesystem, network, or process-tree isolation around
an executed shell command: an approved command (or an Auto-mode command) runs
with the launching account's access. The runner bounds output, applies a
wall-clock timeout, and kills the direct shell child on timeout or cancellation.
The plugin host likewise starts trusted local module executables as child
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

Manual approval mode requires one host approval per reviewable action. Each
dispatch is approved anew; no approval is retained between calls. The approval
binds the exact input/action digest and is rechecked before execution. Auto
mode runs the prepared action only after its exact binding and recheck. A hook `ask` forces manual review even in Auto, and
noninteractive `ask` denies. Hook `deny` is final.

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

## Plugin modules

Plugin modules are trusted local code, not a sandbox boundary. Global module
folders under `~/.siralos/modules` auto-load at session startup. Workspace
folders under `<workspace>/modules` are listed by `/modules` but load only when
the user explicitly passes `--enable-module <name>`; there is no automatic
download or remote installation. Each folder has a strict bounded
`module.toml` and an executable that must stay inside that folder; symlink
entries and links are refused.

The host launches the module executable in its folder with the same
credential-free child environment allowlist used for commands (no provider
credentials), discards its stderr, and speaks newline-delimited JSON-RPC 2.0 on
stdin/stdout. Lines are bounded to 1 MiB, startup handshakes to 5 seconds, and
tool calls to 30 seconds. A timeout, cancellation, spawn failure, protocol
violation, or oversized reply terminates the module process. Module
descriptions, outputs, summaries, and errors are bounded before display; module
tool calls are reviewable actions and require approval like other mutating
tools. Tool stdout is untrusted data subject to the same terminal sanitizer and
evidence projection as other tool output.

Optional module prompt guidance is bounded: at most 16 segments and 64 KiB of
total body text per module, at most 128 bytes per single-line title, and at
most 32 segments and 64 KiB in aggregate across loaded modules. Guidance is
namespaced and appended to stable system instructions; it is advisory only and
grants no authority. Modules without a `guidance/list` method are accepted
with no guidance, while malformed or oversized guidance refuses startup.

Optional module context segments are bounded identically: at most 16 segments
and 64 KiB of total body text per module, 128 bytes per title, and at most 32
segments and 64 KiB in aggregate. Context segments map only to the contextual
or volatile stability layers, are advisory only, and grant no authority.
Malformed or oversized context refuses startup; modules without a
`context/list` method are accepted with no context.

Modules may advertise at most 8 PreToolUse hooks each and 32 across all loaded
modules. Plugin hooks run after the workspace whitelist and configured hooks,
receive the exact tool name and input, and return only `allow`, `ask`, or
`deny`. Their decisions combine to the most restrictive outcome and can never
grant authority. Any transport failure, timeout, cancellation, malformed
reply, invalid decision, or hook error denies the call; hook invocation is
bounded to 5 seconds and cancellation terminates the module process.

Modules may advertise at most 8 background services each and 32 across all
loaded modules. The host starts every advertised service during module startup;
a service-start error refuses the session. Services run as trusted local code
inside the module process with the launching account's access and the
allowlisted child environment, and they stop when that process terminates.
Rebuild validation performs the same startup handshakes, including service
starts, in temporary processes that are dropped immediately afterward.

Modules may advertise bounded model provider routes (at most 4 per module, 32
models each). A trusted user configuration can explicitly select a module
provider id as the session route; reserved builtin provider ids are refused.
Requests to `providers/complete` carry provider-visible conversation items,
tool definitions, and system context to the trusted local module process; no
provider credentials are injected, and credential or endpoint settings on a
module provider route are rejected. Model selection is limited to advertised
model ids. Replies, tool calls, and text are bounded before becoming native
provider events.

Optional module UI notices are read-only startup lines. Each module may publish
at most 4 notices; each has an id of at most 64 bytes and single-line text of
at most 256 bytes with no control characters. At most 16 notices are accepted
across all loaded modules. Interactive frontends render them once through the
sanitized startup-notice path, prefixed with `module <name>: `. Notices never
enter model context and grant no authority. Malformed or oversized listings
refuse startup; modules without a `ui/list` method are accepted with no
notices.

Optional app and thing-kind catalogs are discovery metadata. A module may
publish at most 4 apps and 8 thing kinds; ids are at most 64 bytes, and
descriptions are non-empty single-line text of at most 256 bytes without
control characters. At most 16 apps and 32 thing kinds are accepted across
loaded modules. Malformed or oversized catalogs refuse startup; modules without
the methods are accepted with empty catalogs. Descriptors never enter model
context, grant no authority, and do not execute apps or mutate things.

## PreToolUse hooks

Hooks come only from trusted user configuration. Each command is an executable
argv (no shell string) with bounded argv size and count. It receives one bounded
JSON payload on stdin and may return exactly `allow`, `ask`, or `deny` after a
zero exit. Invalid output, non-zero exit, spawn failure, timeout, cancellation,
and oversize streams fail closed as deny. Hooks cannot rewrite tool input.

## Protected data

- Provider credentials live only in trusted user configuration and are redacted
  from display and diagnostics. A child command does not receive them from
  Siralos, and neither does a plugin module.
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
- Skills and prompts are bounded declarative guidance only. They cannot grant
  capability.

## Known boundaries

- No OS sandbox or network isolation exists; approved commands are trusted to
  act as the user.
- Full-access mode has no containment or protected-path boundary; grant it only
  when host-wide model file access is intended.
- The plugin host implements tools, stable prompt guidance, contextual/volatile
  context contributions, PreToolUse hooks, services, module providers, and
  read-only startup UI notices. App/thing-kind catalogs are discovery-only; app
  execution and thing mutation are not implemented.
