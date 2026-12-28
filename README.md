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
- `--full-access` — request host-wide access (parsed, but currently refused)

## What is implemented

- Interactive TUI and one-turn headless `--print` using the same session
  composition and tool loop.
- Workspace tools `list`, `read`, `search`, `write`, and `edit`, plus the
  permission-only `bash` tool. Deletion is not offered.
- Manual and Auto approval modes, exact one-time approval binding, post-approval
  rechecks, and a path-free append-only approval audit.
- Default workspace permissions with a positive read/write whitelist, runtime
  `/permissions` commands, and the PreToolUse hook chain in trusted user config.
- Durable per-change undo entries under the user state directory.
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

- Host-wide full-access mode is approved but not implemented yet; selecting it
  currently returns an explicit refusal. Workspace file tools remain
  workspace-contained.
- The out-of-process JSON-RPC plugin host and Rust plugin SDK are approved but
  not implemented yet; `/modules` reports no installed modules.
- `bash` is permission-only: an approved or Auto-mode command runs with the
  launching account's filesystem and network access. No OS sandbox is claimed.

See [DESIGN.md](DESIGN.md), [SECURITY.md](SECURITY.md), and
[DEVELOPMENT.md](DEVELOPMENT.md).
