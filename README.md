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
- `--enable-module <name>` — enable one workspace-local plugin module
  (repeatable; global modules auto-load)

## What is implemented

- Interactive TUI and one-turn headless `--print` using the same session
  composition and tool loop.
- Workspace tools `list`, `read`, `search`, `write`, and `edit`, plus the
  permission-only `bash` tool. Deletion is not offered.
- Manual and Auto approval modes, exact-action approval binding, post-approval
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
- Out-of-process JSON-RPC plugin modules for the tool, stable prompt-guidance,
  context-contribution, PreToolUse hook, service, provider, read-only UI
  notice, and app/thing-kind catalog phases, with the `siralos-plugin-sdk`
  crate and a reference echo executable.

## Plugin modules

Global module folders under `~/.siralos/modules/<name>/` auto-load. Local
folders under `<workspace>/modules/<name>/` are listed by `/modules` but stay
disabled until enabled with `--enable-module <name>`. A module folder contains
a strict manifest and a module-owned executable:

```toml
format = 1
version = "0.1.0"
command = "my-module"
```

The executable implements `siralos_plugin_sdk::Plugin` and calls
`run_plugin`, speaking newline-delimited JSON-RPC 2.0 on standard input and
output. Tools appear as `<module>.<tool>`, require approval, and are reported
by `/modules`. Build the reference executable with
`cargo build -p siralos-plugin-sdk --bin siralos-plugin-echo`.

A module may also return stable prompt-guidance segments from `guidance/list`
by implementing `Plugin::guidance()` (the default is empty). Segments are
bounded, namespaced as `siralos-project-plugin/<module>/<id>`, titled
`Plugin <module>: <title>`, and ordered after built-in, personal, and project
instructions and before one-turn skill guidance.

A module may contribute contextual or volatile prompt segments from
`context/list` by implementing `Plugin::context()`. Segments are bounded,
namespaced as `siralos-context-plugin/<module>/<id>`, titled `Plugin <module>:
<title>`, and mapped to the contextual or volatile stability layer. Stable
instructions belong to `guidance/list`.

A module may advertise PreToolUse hooks from `hooks/list` and implement
`Plugin::pre_tool_use()` returning `allow`, `ask`, or `deny`. Plugin hooks
join the session's fail-closed PreToolUse chain after workspace and configured
hooks; they can only restrict a call, and any hook error, timeout, cancellation,
or invalid decision denies. Each module may advertise at most 8 hooks, with at
most 32 across all loaded modules.

A module may advertise background services from `services/list` and implement
`Plugin::services()` and `Plugin::start_service()`. The host starts each
advertised service during module startup; services are bounded to 8 per module
and 32 across all loaded modules, and a failed service start refuses startup.
Services run inside the module process and stop when that process terminates.

A module may advertise model provider routes from `providers/list` and
implement `Plugin::providers()` and `Plugin::complete()`. Select a route by
setting the trusted user configuration `provider` field to the advertised
provider id; the configured model must be one of the route's advertised models
(otherwise the provider's first model is used). Module provider routes reject
credential and endpoint settings, report the protocol label `module`, and
participate in `/models` and `/model` for their advertised models.

A module may publish read-only startup notices from `ui/list` by implementing
`Plugin::ui()`. Each module may publish at most 4 single-line notices (at most
256 bytes each), with at most 16 notices across loaded modules; malformed or
oversized listings refuse startup. Interactive frontends render them once at
startup as `module <name>: <text>`, through the terminal sanitizer. Notices
never enter model context and do not add commands, panels, or form controls.

A module may publish discovery-only app and thing-kind descriptors from
`apps/list` and `thing_kinds/list` by implementing `Plugin::apps()` and
`Plugin::thing_kinds()`. At most 4 apps and 8 thing kinds are accepted per
module, with at most 16 apps and 32 thing kinds across loaded modules. Ids,
descriptions, and counts are validated; malformed or oversized catalogs refuse
startup. The host exposes the catalogs to its components and reports counts in
`/modules`; this phase does not execute apps, add commands, or mutate things.

## Current limits

- Full-access mode is explicit and host-wide: `list`, `read`, `search`,
  `write`, and `edit` can reach any path the launching account can access,
  including protected control files and credential-bearing files, and report
  normalized absolute host paths for targets outside the workspace. Approval
  and PreToolUse hook gates still apply. Workspace-contained defaults remain
  active without this mode.
- The plugin host currently implements tools, stable prompt guidance,
  contextual/volatile context contributions, PreToolUse hooks, services,
  module-backed providers, read-only startup UI notices, and discovery-only
  app/thing-kind catalogs. App execution and thing mutation are not
  implemented. Modules are trusted local executables, not sandboxed code, and
  there is no remote installation. Module folders are loaded at session
  startup, so module changes
  take effect on the next session; `/rebuild` revalidates the active module
  catalog, manifests, and startup handshakes (including service starts in
  temporary processes that are dropped) all-or-nothing alongside the workspace
  document and skills.
- `bash` is permission-only: an approved or Auto-mode command runs with the
  launching account's filesystem and network access. No OS sandbox is claimed.

See [DESIGN.md](DESIGN.md), [SECURITY.md](SECURITY.md), and
[DEVELOPMENT.md](DEVELOPMENT.md).
