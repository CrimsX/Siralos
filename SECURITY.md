# Security

Siralos treats model output and all external content as untrusted. Capability
comes from the host session, not from prompts, files, skills, or tools.

## Execution boundary

During this refactor the host supports workspace tools plus the permission-only
`bash` runner. There is no filesystem, network, or process-tree isolation around
an executed shell command: an approved command (or an Auto-mode command) runs
with the launching account's access. The runner bounds output, applies a
wall-clock timeout, and kills the direct shell child on timeout or cancellation.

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

## PreToolUse hooks

Hooks come only from trusted user configuration. Each command is an executable
argv (no shell string) with bounded argv size and count. It receives one bounded
JSON payload on stdin and may return exactly `allow`, `ask`, or `deny` after a
zero exit. Invalid output, non-zero exit, spawn failure, timeout, cancellation,
and oversize streams fail closed as deny. Hooks cannot rewrite tool input.

## Protected data

- Provider credentials live only in trusted user configuration and are redacted
  from display and diagnostics. A child command does not receive them from
  Siralos.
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
- The out-of-process JSON-RPC plugin host remains an approved target not yet
  implemented.
