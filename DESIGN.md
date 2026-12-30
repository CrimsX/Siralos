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

The loop keeps a per-prompt repeat guard. After 3, 5, and 8 consecutive tool
calls with the same name and canonical input it appends a bounded host
reminder after that round's tool results. Reminders are provider-visible
history, never block a call, grant no authority, and reset on the next user
prompt.

One session composition is shared by the TUI and headless runs. The TUI runs it
on a worker thread and exchanges plain display commands/events with the frontend
so the UI clock stays responsive.

## Headless output

Headless `--print` keeps its default sanitized answer text and its one-record
`--json` shape. An additive `--stream` mode (mutually exclusive with `--json`)
writes one NDJSON object per accepted `ToolLoopEvent` as it is drained, ending
with a `final` record. JSON and stream stdout are protocol-only; startup notices
go to stderr. Stream metadata fields are terminal-sanitized and bounded to
4 KiB, text/reasoning chunks to 8 KiB, each non-final line to 32 KiB, streamed
answer text to the 64 KiB turn budget, and streamed reasoning to 64 KiB per
turn; truncation is signalled by `answer_truncated`/`reasoning_truncated`.
The closing `final` record carries the turn's bounded answer and authoritative
outcome and is exempt from the non-final line bound. A stream write failure
stops the observed drain, cancels the turn, and is reported as a headless
output failure.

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

Built-in `read` records an in-memory baseline for the canonical target and
the SHA-256 of the complete bytes it read; a ranged or truncated text read
still counts. `edit` refuses an existing target when that baseline is missing
or no longer matches the current bytes, and successful `write`/`edit` calls
refresh it. The bounded baseline is not authority, is not persisted with
threads, and is cleared by `/new` and `/clear`.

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
  approval record. A manual denial may carry a bounded operator note in the
  denied tool result; it remains a denial and is never retained as authority.
- Trusted PreToolUse hook commands receive tool metadata on stdin and return
  only `allow`, `ask`, or `deny`. Deny wins; ask forces manual review even in
  Auto, and noninteractive ask denies. Hooks never rewrite the payload.
- Each dispatch is approved anew through the Host resolver; no approval is
  retained between calls. Prepared actions are bound to the exact action digest,
  and path-free audit records are append-only under the user state directory.

## Plugins

The plugin host implements the tool, stable prompt-guidance, context-
contribution, PreToolUse hook, service, and provider phases of the extension
model. Plugins do not add commands, UI, or app/thing-kind APIs.
Standalone plugin folders contain a strict `plugin.toml` (`format = 1`,
bounded `version`, and a `command` executable inside that folder) and a
Rust-SDK-built executable. Global folders under `~/.siralos/plugins` auto-load;
workspace folders under `<workspace>/plugins` are listed but require the
per-run `--enable-plugin <name>` selection.

The host starts each plugin executable in its folder with an allowlisted child
environment and speaks bounded newline-delimited JSON-RPC 2.0 over standard
I/O: `initialize`, `tools/list`, `tools/call`, `guidance/list`,
`context/list`, `hooks/list`, `hooks/pre_tool_use`, `services/list`,
`services/start`, `providers/list`, and `providers/complete`. The catalog
is strict and bounded; valid tools register as
`<name>.<tool>` and opt into reviewable manual approval. Optional stable
guidance segments are bounded per plugin and in aggregate, namespaced by
plugin, and appended after built-in, personal, and project instructions.
Optional context segments are likewise bounded and map to the contextual or
volatile stability layers; both layers are serialized after stable guidance
in the bounded provider system context. They are composed at startup and
refreshed explicitly by `/rebuild`. Advertised PreToolUse hooks join the
session chain
after workspace and configured hooks; they can only ask or deny, and every
failure denies. Advertised services start during plugin startup (at most 8 per
plugin and 32 in aggregate); a failed start refuses the session, and services
stop when the plugin process terminates. Plugin providers register bounded
provider ids and model catalogs; the trusted user configuration may select a
plugin provider id as the session route, and its advertised models participate
in `/models` and `/model`. Startup failures refuse the session,
process calls have a bounded timeout, and cancellation or protocol failure
terminates the plugin process. The standalone `siralos-plugin-sdk` crate owns
the wire types, serve loop, and reference echo executable.

Session composition loads plugin folders at startup. `/rebuild` loads and
validates a fresh global/local catalog, manifests, and startup handshakes while
idle, then atomically swaps the plugin tools, guidance/context segments, hooks,
services, and plugin-provider state into the live session. A failed load or
incompatible tool/provider catalog leaves the current plugin state untouched.
Conversation history and settings are preserved; replaced plugin processes are
dropped, stopping their services. When the provider-visible tool definitions
change, a bounded host reminder naming added, removed, and changed tools is
appended to conversation history. Rebuild refuses during an active response.

Only tools, stable prompt guidance, contextual/volatile context contributions,
PreToolUse hooks, services, and plugin providers are exposed in these phases.
Plugins are trusted local code rather than sandboxed extensions.

The separate `siralos-plugin-mcp` crate is a stdio-only MCP bridge implemented
as a trusted plugin executable, not as a core MCP client. It reads a bounded
`mcp.json` in its plugin folder, starts configured local MCP server processes,
performs the initialize/tools-list handshake with 10-second response waits, and
publishes at most 32 MCP tools through the normal plugin tool catalog. Tool
names are normalized and collision-suffixed under `<server>.<tool>`; the host
still adds its plugin namespace, approval gate, evidence projection, and error
bounds. Config supports up to 8 servers, an optional per-server tool allowlist,
and explicit env additions. MCP output is limited to 256 KiB, response lines to
1 MiB, and there are no HTTP/SSE, OAuth, resources, prompts, sampling, roots, or
server-initiated requests.

## Guidance and skills

System guidance is built-in text followed by optional `~/.siralos/prompt.md`,
workspace-root `AGENTS.md`, and any one-turn skill body appended last. Guidance
is bounded and has no authority over tools.

After a successful built-in `read`, the Host walks only that file's workspace
ancestor directories and appends bounded nested `AGENTS.md` files as
`HostReminder` items after the tool round, parent before child. Discovery is
limited to workspace-relative target paths, skips protected control paths and
absolute targets, accepts only bounded regular non-link files, and stops at 8
ancestor levels, 8 files, and 64 KiB of injected nested guidance per
conversation (32 KiB per file). Discovered paths are deduplicated and rearmed
by `/new`, `/clear`, and a successful `/compact`. Discovery never fails the
read and never adds authority; this stream does not reload the root guide.

Folder skills are loaded at startup and rebuild validation. A local folder
overrides a global skill with the same name. A loaded skill becomes
`/<name> <task>`, which appends that skill's body to the projection for that
turn only.

## Context and providers

The context engine bounds segment sizes, estimates tokens, classifies pressure,
trims while preserving message/tool pairs, and sanitizes tool evidence before
sending it to a provider. Projection produces a provider-neutral request and a
detached last-projection snapshot for `/context`, `/tools`, and the footer.

## Repository initialization

`/init` is an idle-only interactive TUI command with no arguments; the
repository's test-only stdio driver mirrors the same flow. It asks the
active provider for a root `AGENTS.md` in a fresh `Conversation` that has no
access to the live conversation, personal or project guidance, skills, plugin
tools, hooks, approvals, or session whitelists. Its private ToolRegistry
contains only default-mode, workspace-contained built-in `list`, `search`, and
`read`, and the projection allows only those names; the pass is bounded to
eight provider tool rounds and its provider usage is harvested into the normal
session metrics. Raw history and saved threads are untouched. Existing
`AGENTS.md` content is refused by the default protected-path read rule and is
never part of the draft request; only its preview digest is held host-side.

The host removes at most one outer Markdown fence, normalizes CRLF, applies the
shared terminal sanitizer before approval so the written bytes match the
displayed draft, requires non-empty content, and enforces 64 KiB and 900
lines. The complete sanitized draft and a clear replacement notice are shown
before confirmation. Decline, Esc, cancellation, provider or tool-loop
failure, or an invalid draft leaves the target untouched.

The worker keeps one pending preview id. Confirmation re-observes root
`AGENTS.md` (absence or a regular file only), requires the same digest or
absence, stages the bytes with the shared atomic writer, commits after its
advisory compare-and-swap check and atomic rename (the atomic module's
documented residual check-to-rename pathname race applies), and verifies the
written bytes. This dedicated host-only
path is hardcoded to root `AGENTS.md`, is unreachable as a model tool, and
creates no undo entry. The success report tells the user to restart to apply
the guidance. Ordinary `write`/`edit` retain their existing protected-path
behavior, including the FullAccess exception. Nested `AGENTS.md` generation
and desktop UI support are out of scope.

## Context compaction

`/compact` is explicit, idle-only, and session-local. It makes one tool-free
provider call over the same provider-visible, projected messages a normal turn
would send, plus a Host summary instruction. The bounded assistant text
(16 KiB including framing) is injected as a model-generated `HostReminder`
between the preserved opening and recent tail; new turns join the tail. Raw
conversation history is never rewritten, so undo, thread saves, and resume keep
the original items. The summary is not restored from threads and is discarded
whenever raw history is pruned, reseeded, or cleared. A provider failure,
cancellation, output-limit stop, empty summary, or tool-call proposal leaves the
previous provider view unchanged. Deterministic trimming and pressure handling
remain the fallback, and no automatic summarizer runs.

Providers are the deterministic fake and one shared HTTP client used for the
OpenAI-compatible and Anthropic Messages protocols. Named routes have fixed
endpoints; generic routes support live model/endpoint/protocol/credential
updates. Secrets are redacted from diagnostics and displays.

HTTP provider request setup retries transient failures before a usable
response or any stream event exists: up to three retries for 408/429/selected
5xx server statuses and for connect/timeout/request transport errors, with
capped exponential delays (250 ms, 500 ms, 1 s), cancel-aware waits, and a
provider `Retry-After` delta-seconds value clamped to 5 seconds. Each retry
replays the identical serialized request. Certificate, client-build, JSON,
non-retryable status, and post-stream failures are never replayed; plugin
providers own their failure policy. The display-only provider round timer
spans all attempts, and an exhausted budget reports the retry count in the
final failure text. Retry facts are not persisted and there is no prefix
pinning or unbounded retry mode.

## Persistence

User state is private under the platform state directory
(`~/.siralos`): trusted configuration, prompt, skills, approval audit, undo
entries, conversation threads, and user-installed plugins. Threads
persist provider-visible history only and restore no authority.

Saved-session management is bounded and path-free. `/sessions` lists readable
thread ids, timestamps, item counts, and the active marker, inspecting at most
twice the retention count plus two entries. `/resume <id>` validates the id and
snapshot, moves the active pointer, and seeds the conversation with the saved
provider-visible history while idle; it clears read baselines, nested-guidance
dedupe, compaction, round counters, and the failure ledger, and restores no
authority. `/rewind <turns>` (1-32) removes that many complete trailing user
turns and their paired items from authoritative history, invalidates
compaction, the repeat guard, read baselines, and nested-guidance dedupe, and
saves the rewound snapshot for the active thread. Files and undo entries are
never touched by a conversation rewind.

## Planned extensions

The retired Wasm plugin platform is replaced by trusted out-of-process JSON-RPC
plugins and the Rust SDK. The tool, prompt-guidance, context-contribution,
PreToolUse hook, service, and provider phases are implemented. Plugins remain
local code without plugin commands, UI, or app/thing-kind catalogs.
