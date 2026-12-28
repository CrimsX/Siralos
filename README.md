# Siralos

Siralos is a lean, local AI coding harness written in Rust. The host owns the
conversation, tools, permissions, approvals, undo entries, and provider
credentials. Model output is untrusted input; every effect goes through a Host
gate.

## Run

```powershell
cargo run --bin siralos                 # interactive terminal UI
cargo run --bin siralos -- --print "hello"
cargo run --bin siralos -- --help
```

Startup session flags work for interactive and headless runs:

- `--auto` / `--manual` — select approval mode (manual is the default)
- `--read <path>` / `--write <path>` — narrow the positive workspace whitelist (repeatable)
- `--full-access` — select host-wide access; the workspace whitelist,
  containment, exclusion, and protected-path guards do not apply

## What is implemented

- Interactive TUI and one-turn headless `--print` using the same session
  composition and tool loop.
- Workspace tools `list`, `read`, `search`, `write`, and `edit`, plus the
  permission-only `bash` tool. Deletion is not offered.
- Manual and Auto approval modes, exact one-time approval binding, post-approval
  rechecks, and a path-free append-only approval audit.
- Default workspace permissions with a positive read/write whitelist, optional
  host-wide full-access mode, runtime `/permissions` commands, and the
  PreToolUse hook chain in trusted user config.
- Durable per-change undo entries under the user state directory, including
  exact-digest undo of full-access changes.
- Folder skills as one-turn guidance commands: global
  `~/.siralos/skills/<name>/SKILL.md` and local
  `<cwd>/.agents/skills/<name>/SKILL.md`, with local overrides.
- Bounded context projection, pressure handling, pair-preserving trimming, and
  evidence sanitization.
- Provider support: deterministic fake, shared OpenAI-compatible HTTP client,
  and Anthropic Messages mapping; `/provider setup`, `/model`, `/models`.
- Durable conversation threads containing only provider-visible history.
- Trusted user configuration at `~/.siralos/config.json` with `provider` and
  `hooks` sections; workspace `siralos.toml` accepts only `[context]`.

## Current limits

- Full-access mode is explicit and host-wide: `list`, `read`, `search`,
  `write`, and `edit` can reach any path the launching account can access,
  including protected control files and credential-bearing files, and report
  normalized absolute host paths for targets outside the workspace. Approval
  and PreToolUse hook gates still apply. Workspace-contained defaults remain
  active without this mode.
- The out-of-process JSON-RPC plugin host and Rust plugin SDK are approved but
  not implemented yet; `/modules` reports no installed modules.
- `bash` is permission-only: an approved or Auto-mode command runs with the
  launching account's filesystem and network access. No OS sandbox is claimed.

See [DESIGN.md](DESIGN.md), [SECURITY.md](SECURITY.md), and
[DEVELOPMENT.md](DEVELOPMENT.md).
