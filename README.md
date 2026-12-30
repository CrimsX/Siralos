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
- `--enable-plugin <name>` — enable one workspace-local plugin
  (repeatable; global plugins auto-load)

## What is implemented

- Interactive TUI and one-turn headless `--print` using the same session
  composition and tool loop. Headless output is plain sanitized answer text by
  default, one `--json` record, or additive `--stream` NDJSON events closed by
  a `final` record (protocol-only stdout; notices go to stderr in both
  structured modes).
- Workspace tools `list`, `read`, `search`, `write`, and `edit`, plus the
  permission-only `bash` tool. Deletion is not offered.
- A per-session read baseline for built-in edits: the built-in `read` tool
  must have observed an existing file and its bytes must be unchanged since
  then; successful writes/edits refresh the baseline, and `/new`/`/clear`
  discard it.
- An advisory repeated-tool-call reminder after 3, 5, and 8 consecutive
  identical calls, using the canonical tool input. It never blocks a call.
- Manual and Auto approval modes, exact-action approval binding, post-approval
  rechecks, optional bounded denial feedback, and a path-free append-only
  approval audit.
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
- Manual `/compact` summarizes earlier provider context in the current session
  (raw history, saved threads, and undo state stay unchanged).
- Interactive `/init` drafts root `AGENTS.md` with the active provider through
  an isolated, workspace-contained `list`/`read`/`search` pass. The complete
  sanitized draft (at most 64 KiB and 900 lines) is shown before confirmation;
  creating or replacing `AGENTS.md` is atomic, rechecks the previewed target,
  and leaves ordinary default-mode protected-path tool behavior unchanged.
  Restart the session to apply the written guidance.
- Path-scoped nested `AGENTS.md` guidance after successful built-in reads,
  discovered root-to-leaf within the workspace, bounded, deduplicated, and
  advisory only.
- Provider support: deterministic fake, shared OpenAI-compatible HTTP client,
  and Anthropic Messages mapping; `/provider setup`, `/model`, `/models`.
- Bounded HTTP provider retries at request setup: up to three retries for
  transient 429/5xx statuses and transport failures, with capped exponential
  backoff and a bounded `Retry-After`, never after a stream starts.
- Durable conversation threads containing only provider-visible history.
  `/sessions` lists bounded, path-free saved-thread summaries; `/resume <id>`
  validates and switches to a saved thread while idle; `/rewind <turns>` removes
  recent complete user turns from the conversation only (files and undo entries
  remain).
- Trusted user configuration at `~/.siralos/config.json` with `provider` and
  `hooks` sections; workspace `siralos.toml` accepts only `[context]`.
- Out-of-process JSON-RPC plugins for the tool, stable prompt-guidance,
  context-contribution, PreToolUse hook, service, and provider extension
  phases, with the `siralos-plugin-sdk` crate and a reference echo executable.

## Plugins

Global plugin folders under `~/.siralos/plugins/<name>/` auto-load. Local
folders under `<workspace>/plugins/<name>/` are listed by `/plugins` but stay
disabled until enabled with `--enable-plugin <name>`. A plugin folder contains
a strict manifest and a plugin-owned executable:

```toml
format = 1
version = "0.1.0"
command = "my-plugin"
```

The executable implements `siralos_plugin_sdk::Plugin` and calls
`run_plugin`, speaking newline-delimited JSON-RPC 2.0 on standard input and
output. Tools appear as `<name>.<tool>`, require approval, and are reported
by `/plugins`. Build the reference executable with
`cargo build -p siralos-plugin-sdk --bin siralos-plugin-echo`.

A plugin may also return stable prompt-guidance segments from `guidance/list`
by implementing `Plugin::guidance()` (the default is empty). Segments are
bounded, namespaced as `siralos-project-plugin/<name>/<id>`, titled
`Plugin <name>: <title>`, and ordered after built-in, personal, and project
instructions and before one-turn skill guidance.

A plugin may contribute contextual or volatile prompt segments from
`context/list` by implementing `Plugin::context()`. Segments are bounded,
namespaced as `siralos-context-plugin/<name>/<id>`, titled `Plugin <name>:
<title>`, and mapped to the contextual or volatile stability layer. Both
layers are included, after stable guidance, in the bounded provider system
context. Plugin context is loaded at session startup and refreshed by
`/rebuild`. Stable instructions belong to `guidance/list`.

A plugin may advertise PreToolUse hooks from `hooks/list` and implement
`Plugin::pre_tool_use()` returning `allow`, `ask`, or `deny`. Plugin hooks
join the session's fail-closed PreToolUse chain after workspace and configured
hooks; they can only restrict a call, and any hook error, timeout, cancellation,
or invalid decision denies. Each plugin may advertise at most 8 hooks, with at
most 32 across all loaded plugins.

A plugin may advertise background services from `services/list` and implement
`Plugin::services()` and `Plugin::start_service()`. The host starts each
advertised service during plugin startup; services are bounded to 8 per plugin
and 32 across all loaded plugins, and a failed service start refuses startup.
Services run inside the plugin process and stop when that process terminates.

A plugin may advertise model provider routes from `providers/list` and
implement `Plugin::providers()` and `Plugin::complete()`. Select a route by
setting the trusted user configuration `provider` field to the advertised
provider id; the configured model must be one of the route's advertised models
(otherwise the provider's first model is used). Plugin provider routes reject
credential and endpoint settings, report the protocol label `plugin`, and
participate in `/models` and `/model` for their advertised models.

### MCP bridge plugin

The separate `siralos-plugin-mcp` crate is a trusted Siralos plugin executable
that bridges stdio Model Context Protocol servers into the normal plugin tool
phase. Build it with
`cargo build -p siralos-plugin-mcp --bin siralos-plugin-mcp`, then copy the
executable into a plugin folder (for example
`~/.siralos/plugins/mcp/siralos-plugin-mcp`) with a strict `plugin.toml` whose
`command` names it. The bridge reads a bounded `mcp.json` from that same plugin
folder:

```json
{
  "servers": [
    {
      "name": "local",
      "command": "my-mcp-server",
      "args": ["--stdio"],
      "env": {},
      "tools": ["example_tool"]
    }
  ]
}
```

`tools` is an optional allowlist; without it every server tool is exposed up to
the bridge limit of 32. Tools appear under the plugin namespace, for example
`<plugin>.<server>.<tool>`. The bridge supports stdio JSON-RPC MCP servers and
text/structured tool results only: there is no HTTP/SSE transport, OAuth,
remote installation, resources, prompts, sampling, roots, or server-initiated
request support. Up to 8 servers and 32 tools are accepted; config is bounded
to 64 KiB, outgoing/incoming lines to 1 MiB, each response wait to 10 seconds,
and each tool output to 256 KiB. MCP tool calls still require the host's normal
approval and permissions; MCP servers are trusted local processes and the
host's allowlisted child environment is inherited, with only explicitly
configured per-server `env` additions. No MCP code runs in Siralos core.

`/rebuild` reloads plugin code into the current session while idle. It loads and
validates a fresh plugin set, then atomically replaces plugin tools,
guidance/context segments, hooks, services, and plugin-provider behavior. A
failed load, duplicate tool, or incompatible provider catalog leaves the active
plugins unchanged. Conversation history and settings are preserved; services in
replaced plugin processes stop when the old runtime is dropped. When the
provider-visible tool definitions change, a bounded host reminder naming added,
removed, and changed tools is appended to conversation history.

## Current limits

- Full-access mode is explicit and host-wide: `list`, `read`, `search`,
  `write`, and `edit` can reach any path the launching account can access,
  including protected control files and credential-bearing files, and report
  normalized absolute host paths for targets outside the workspace. Approval
  and PreToolUse hook gates still apply. Workspace-contained defaults remain
  active without this mode.
- The plugin host currently implements tools, stable prompt guidance,
  contextual/volatile context contributions, PreToolUse hooks, services, and
  plugin-backed providers. Plugins do not add commands, UI, or app/thing-kind
  surfaces. They are trusted local executables, not sandboxed code, and there
  is no remote installation. Plugin folders are loaded
  at session startup and `/rebuild` atomically reloads them into the active
  session; plugin edits take effect without restarting Siralos. Rebuild refuses
  while a response is active.
- `bash` is permission-only: an approved or Auto-mode command runs with the
  launching account's filesystem and network access. No OS sandbox is claimed.

See [DESIGN.md](DESIGN.md), [SECURITY.md](SECURITY.md), and
[DEVELOPMENT.md](DEVELOPMENT.md).
