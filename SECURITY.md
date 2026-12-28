# Security

Siralos treats model output and all external content as untrusted. Capability
comes from the host session, not from prompts, files, skills, or tools.

## Execution boundary

During this refactor the host supports workspace tools plus the permission-only
`bash` runner. There is no filesystem, network, or process-tree isolation around
an executed shell command: an approved command (or an Auto-mode command) runs
with the launching account's access. The runner bounds output, applies a
wall-clock timeout, and kills the direct shell child on timeout or cancellation.

The workspace tools still enforce canonical-root containment, bounded reads and
listings, and protected write targets. Deletion is not available. Bash is not
confined by the workspace whitelist.

## Permissions and approvals

The default permission mode begins with the whole workspace readable and
writable. The positive whitelist narrows read and write coverage; write entries
imply read entries. Workspace tools enforce the whitelist and the session
PreToolUse chain denies a forbidden path before any approval prompt or effect.
Encoded path spelling, traversal, and symlink escape are rejected by the shared
workspace resolver.

Manual approval mode requires one host approval per reviewable action. The
approval binds the exact input/action digest, is single-use, and is rechecked
before execution. Auto mode runs the prepared action only after its exact
binding and recheck. A hook `ask` forces manual review even in Auto, and
noninteractive `ask` denies. Hook `deny` is final.

Host-wide full-access mode is not implemented yet. `/permissions full-access`
and `--full-access` fail with an explicit refusal, and default containment
remains active.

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
- Ordinary workspace reads exclude protected credential and control paths;
  ordinary writes refuse protected behavioral configuration and secret paths.
- The terminal sanitizer is the single output boundary for model text and
  diagnostics.
- Undo entries live outside the workspace under the state directory and carry
  exact before/after digests. Restores use atomic compare-and-swap checks;
  legacy checkpoint directories are never modified.
- Conversation threads store only provider-visible history. They restore no
  grants, approvals, or filesystem authority and use last-writer-wins saves.
- Skills and prompts are bounded declarative guidance only. They cannot grant
  capability.

## Known boundaries

- No OS sandbox or network isolation exists; approved commands are trusted to
  act as the user.
- Full-access host-wide permissions and the out-of-process plugin host remain
  approved targets not yet implemented.
