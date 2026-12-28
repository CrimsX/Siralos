# Design

Siralos is one local coding session with an inspectable execution boundary. The
approved direction is a small host, a short tool loop, declarative guidance, and
out-of-process extensions.

## Ownership

- **`siralos-core`** — domain-neutral host semantics: tool loop and approval
  gates, permissions and whitelist types, projection, provider-neutral events,
  workspace path validation, and thread/identity primitives.
- **`siralos-adapters`** — concrete infrastructure: workspace filesystem
  access, atomic writes and undo storage, permission-only command execution,
  providers, trusted config parsing, hooks, conversation threads, and approval
  audit persistence.
- **`siralos-cli`** — composition root and frontends: startup parsing, TUI,
  worker-thread boundary, headless mode, commands, and terminal presentation.

Dependencies point one way: `cli -> adapters -> core`.

## Turn loop

A turn is bounded: send the current conversation to the provider, collect its
assistant output or tool calls, run tool calls sequentially, append paired
results, and repeat until completion, cancellation, or the hard round cap.
Every prompt and tool call carries one cancellation path, and terminal output
passes through the shared sanitizer.

One session composition is shared by the TUI and headless runs. The TUI runs it
on a worker thread and exchanges plain display commands/events with the frontend
so the UI clock stays responsive.

## Tools and effects

The default registry contains `list`, `read`, `search`, `write`, `edit`,
and `bash`. In the default permission mode, file tools resolve paths against
one canonical root, enforce containment and protected-path rules, and use
bounded I/O. Full-access mode instead accepts absolute host paths and paths that
escape through `..`, skips exclusion and protected-path checks, and ignores the
workspace whitelist; targets outside the workspace are reported by normalized
absolute host path. Mutations in either mode stage same-directory atomic
replacements and record undo entries; created-file undo removes only an
unchanged file.

Permissions and approvals are separate gates:

- There is no per-capability allow/ask/deny policy engine. Registered tools are
  visible unless an optional exact-name projection filter excludes them. A tool
  opts into reviewable approval with `requires_approval`.
- The default permission mode is workspace-scoped with a positive read/write
  whitelist. It starts as the whole workspace; explicit entries narrow it, write
  entries imply read entries, and reset restores the whole workspace.
- Full-access permission mode is host-wide and has no effective whitelist. The
  previously configured whitelist is retained but ignored until the session
  returns to default mode. Full-access mutations remain undoable by exact digest.
- Manual approval mode asks for each reviewable action. Auto runs the prepared
  action after its exact binding and recheck without creating a fake human
  approval record.
- Trusted PreToolUse hook commands receive tool metadata on stdin and return
  only `allow`, `ask`, or `deny`. Deny wins; ask forces manual review even in
  Auto, and noninteractive ask denies. Hooks never rewrite the payload.
- Each dispatch is approved anew through the Host resolver; no approval is
  retained between calls. Prepared actions are bound to the exact action digest,
  and path-free audit records are append-only under the user state directory.

## Plugin modules

The plugin host implements the tool, stable prompt-guidance,
context-contribution, PreToolUse hook, service, provider, read-only UI notice,
and app/thing-kind catalog phases of the approved extension model.
Standalone module folders contain a strict `module.toml` (`format = 1`,
bounded `version`, and a `command` executable inside that folder) and a
Rust-SDK-built executable. Global folders under `~/.siralos/modules` auto-load;
workspace folders under `<workspace>/modules` are listed but require the
per-run `--enable-module <name>` selection.

The host starts each module executable in its folder with an allowlisted child
environment and speaks bounded newline-delimited JSON-RPC 2.0 over standard
I/O: `initialize`, `tools/list`, `tools/call`, `guidance/list`,
`context/list`, `hooks/list`, `hooks/pre_tool_use`, `services/list`,
`services/start`, `providers/list`, `providers/complete`, `ui/list`,
`apps/list`, and `thing_kinds/list`. The catalog
is strict and bounded; valid tools register as
`<module>.<tool>` and opt into reviewable manual approval. Optional stable
guidance segments are bounded per module and in aggregate, namespaced by
module, and appended after built-in, personal, and project instructions.
Optional context segments are likewise bounded and map to the contextual or
volatile stability layers. Advertised PreToolUse hooks join the session chain
after workspace and configured hooks; they can only ask or deny, and every
failure denies. Advertised services start during module startup (at most 8 per
module and 32 in aggregate); a failed start refuses the session, and services
stop when the module process terminates. Module providers register bounded
provider ids and model catalogs; the trusted user configuration may select a
module provider id as the session route, and its advertised models participate
in `/models` and `/model`. Optional `ui/list` notices are bounded read-only
startup lines (at most 4 per module, 16 in aggregate), prefixed with the module
name on display and never entering model context. They do not expose panels,
commands, or layout control. Startup failures refuse the session,
Optional `apps/list` and `thing_kinds/list` catalogs are discovery metadata
(at most 4 apps and 8 thing kinds per module, 16 apps and 32 thing kinds in
aggregate); malformed or oversized catalogs refuse startup. They do not
execute apps, add commands, or mutate things. Startup failures refuse the
session, process calls have a bounded timeout, and cancellation or protocol
failure terminates the module process. The standalone `siralos-plugin-sdk`
crate owns the wire types, serve loop, and reference echo executable.

Session composition loads module folders once. `/rebuild` revalidates the same
global/local catalog, manifests, and startup handshakes all-or-nothing alongside
the workspace document and skills (including service starts in temporary
processes that are dropped), but it does not swap the live session's module
tools or prompts; a restarted session picks up module changes.

The exposed phases are tools, stable prompt guidance, contextual/volatile
context contributions, PreToolUse hooks, services, module providers, and
read-only startup UI notices, plus discovery-only app/thing-kind catalogs.
Modules are trusted local code rather than sandboxed plugins.

## Guidance and skills

System guidance is built-in text followed by optional `~/.siralos/prompt.md`,
workspace-root `AGENTS.md`, and any one-turn skill body appended last. Guidance
is bounded and has no authority over tools.

Folder skills are loaded at startup and rebuild validation. A local folder
overrides a global skill with the same name. A loaded skill becomes
`/<name> <task>`, which appends that skill's body to the projection for that
turn only.

## Context and providers

The context engine bounds segment sizes, estimates tokens, classifies pressure,
trims while preserving message/tool pairs, and sanitizes tool evidence before
sending it to a provider. Projection produces a provider-neutral request and a
detached last-projection snapshot for `/context`, `/tools`, and the footer.

Providers are the deterministic fake and one shared HTTP client used for the
OpenAI-compatible and Anthropic Messages protocols. Named routes have fixed
endpoints; generic routes support live model/endpoint/protocol/credential
updates. Secrets are redacted from diagnostics and displays.

## Persistence

User state is private under the platform state directory
(`~/.siralos`): trusted configuration, prompt, skills, approval audit, undo
entries, conversation threads, and user-installed plugin modules. Threads
persist provider-visible history only and restore no authority.

## Planned extensions

The retired Wasm module platform is replaced by trusted out-of-process JSON-RPC
plugin folders and the Rust SDK. The tool, prompt-guidance, context-contribution,
PreToolUse hook, service, provider, read-only startup-notice UI, and
app/thing-kind catalog phases are implemented. Read-only startup notices are
the new plugin UI API; there is no panel, layout, or command contribution host.
App/thing-kind catalogs are discovery metadata only: this refactor does not
add app execution or thing mutation surfaces.
