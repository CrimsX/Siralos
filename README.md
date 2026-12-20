# Siralos

Siralos is a minimal, declarative AI coding harness with an inspectable
execution environment.

Declarative configuration says what the model is given. Context shows what
Siralos gives it. The Host controls what it can do.

_Probabilistic reasoning. Deterministic execution._ The host places host-owned
validation, policy, evidence, and controlled effects around probabilistic model
reasoning, and stays small by moving sophistication into declarative
configuration, Skills, and explicitly installed Modules
([ADR 0036](docs/adr/0036-lean-product-composition-and-extension-model.md)).

[![Rust CI](https://github.com/CrimsX/Siralos/actions/workflows/rust.yml/badge.svg)](https://github.com/CrimsX/Siralos/actions/workflows/rust.yml)
[![CodeQL](https://github.com/CrimsX/Siralos/actions/workflows/codeql.yml/badge.svg)](https://github.com/CrimsX/Siralos/actions/workflows/codeql.yml)

> **Siralos is pre-1.0 and under active development**, so the surface is still
> moving. Milestone status, verification records, and the current frontier live in
> [ROADMAP.md](ROADMAP.md). This page describes what the product is and how to run
> it.

## Contents

- [What Siralos is](#what-siralos-is)
- [What Siralos is not](#what-siralos-is-not)
- [Status vocabulary](#status-vocabulary)
- [Requirements](#requirements)
- [Quickstart](#quickstart)
- [Configure a workspace](#configure-a-workspace)
- [Run it](#run-it)
- [Optional Godot support](#optional-godot-support)
- [Architecture](#architecture)
- [Verification](#verification)
- [Documentation](#documentation)
- [Security](#security)
- [License](#license)

## What Siralos is

A model can reason and propose. It does not own Siralos state or authority. The
host owns the path from proposal to evidence:

```text
model proposal
    ↓
host validation
    ↓
policy and capability enforcement
    ↓
controlled effect
    ↓
verification and evidence
```

The core is provider-neutral and domain-neutral, and optional modules add
specialized intelligence without gaining host capabilities. Godot Engine is the
first and currently only optional module.

What that buys you:

- Deterministic Host decisions around probabilistic reasoning
- Inspectable, provenance-bearing model Context
- Explicit capability and fail-closed authority boundaries
- Revision-bound, verifiable effects
- Evidence, replay, and differential verification
- Optional, capability-scoped specialization instead of core feature growth

## What Siralos is not

- **Not an agent framework.** No multi-agent machinery, no TaskGraph, no generic
  workflow engine, no module marketplace, no automatic acquisition, and no
  general Hooks. These are deliberately not committed, and may be reconsidered
  only from concrete demand and evidence
  ([ADR 0036](docs/adr/0036-lean-product-composition-and-extension-model.md)).
- **Not a state owner.** Task state is host-owned; model completion is a request
  the host evaluates against its own acceptance evidence.
- **Not an OS sandbox.** The architecture checks in this repository are
  developer guardrails, not a process boundary. Approved `bash` commands do run,
  on every platform under a permission-only backend that executes the exact
  approved invocation with the launching account's filesystem and network access
  and claims no filesystem, network, or process-tree isolation; the confining
  backend and its pinned runtime were deleted (ADR 0043, slice (c)). Effects
  whose security boundary is not mechanically enforced still report
  `unavailable`.
  [SECURITY.md](SECURITY.md) records the current and future boundaries.
- **Not a general desktop application.** The terminal remains the default
  frontend and the only cross-platform UI. On Windows, the opt-in built-in
  desktop proof launches with `cargo run --locked --bin siralos -- --desktop`
  over the same Read-scoped Host worker; its milestone and platform scope are
  in [ROADMAP.md](ROADMAP.md) §11. Linux desktop verification is deferred.
- **Not a Godot tool.** Godot is one optional module, installed explicitly.
  Nothing is enabled merely because `project.godot` exists.
- **Not a credential store.** `env:NAME` credentials are resolved from the
  environment and copied into a redacted, non-serializable credential retained
  by the live provider for its provider/session lifetime. The trusted user
  configuration's `provider` section also accepts a literal `key:VALUE`; that
  value remains plaintext in `~/.siralos/config.json` and is also copied into
  the live credential. A workspace cannot declare a credential, an endpoint, or
  any other route field: the document has no route key, and a `[profile]` table
  is refused whole (ADR 0045 S3.1, S3.3).

## Status vocabulary

- **CURRENT** — implemented and verified in the repository today.
- **TARGET** — committed product direction for a future stage (Views where
  justified, additional Modules). A target item is described as direction, never
  as shipped.
- **FUTURE / NOT DUE** — deliberately not committed, and reconsidered only from
  concrete demand and evidence.

## Requirements

- Rust, pinned by `rust-toolchain.toml`
- Node.js 24 and npm 11.13.0 (`.nvmrc`) for the repository quality gate
- Git
- On Windows, the MSVC build tools and the Windows SDK, because the pinned
  channel resolves to its default host toolchain —
  `x86_64-pc-windows-msvc`, which is what `rustup show active-toolchain`
  reports. `rust-toolchain.toml` pins the channel and no target, so nothing
  here builds for `x86_64-pc-windows-gnu` and no MinGW-w64 toolchain is
  needed on `PATH`.

## Quickstart

```bash
git clone https://github.com/CrimsX/Siralos.git siralos
cd siralos
npm ci
cargo run --locked --bin siralos -- --version
```

`--help` lists the whole command surface:

```bash
cargo run --locked --bin siralos -- --help
```

To install or migrate a stable-launcher entry, run
`cargo run --locked --bin siralos -- self install --entry <path> [--stage <dir>]`.
`--entry` is required: omitting it is a usage error, not a default to the
running executable. A plain entry without an installation journal is
unmanaged: `self activate` and `self rollback` refuse it with a typed,
path-free migration instruction instead of moving images aside. Run `self
install --entry <path>` once to migrate it; retired
`installation-<key>.json` files are never read, written, or deleted. The
install, activation, and rollback rules are in
[docs/development/SELF_UPDATE.md](docs/development/SELF_UPDATE.md).

### An offline first turn

Siralos includes a deterministic fake provider, so a first turn needs no credential
and no network. Create a workspace directory with a document in it:

```bash
mkdir demo
```

```toml
# demo/siralos.toml
context = "live"        # optional; the document also accepts [modules] and [skills]
```

The route is machine-local, in `~/.siralos/config.json` (a workspace cannot
declare one); omit it to use the deterministic fake, or declare
`{"provider":{"provider":"deterministic-fake","model":"echo"}}` there. Then run
one turn headlessly against the workspace:

```bash
cargo run --locked --bin siralos -- --cwd demo --print "hello" --json
```

`--print` answers one prompt without any interactive frontend, `--json` emits
one structured record instead of the answer text, and `--cwd` chooses the
workspace root (the default is the working directory).

### The interactive frontend

```bash
npm run siralos            # debug build
npm run siralos:release    # release build
```

The terminal frontend applies streamed text as it arrives, in chunks, and
coalesces repaints through one 16 ms leading-and-trailing throttle (at most
about 60 automatic frames a second); a handled key still echoes at once.

`F2` toggles the declarative UI panels: a tab bar plus 2x2 split of
host-rendered data views over the same terminal (`[` and `]` switch tabs,
`F2`/`Esc` returns to the transcript). Panels are declared in workspace
`.siralos/ui.toml` (`/ui-list`, `/ui-add`, `/ui-edit`, `/ui-remove`,
`/ui-preview`) or contributed by declared modules; they are data, never
code — every feed reuses an existing read-only surface and all text passes
the terminal sanitizer ([ADR 0039](docs/adr/0039-modular-terminal-ui-components.md)).

`/cost` reports this session's provider-reported token totals — `input`,
`output`, and `cached` — as exact integers. A dimension the provider never
reported prints `not reported` rather than a zero, and the report states the
unit is tokens because no pricing table exists. `cached` is a subset of the
prompt rather than a separate counter. Both frontends read the same
accumulated metrics, so the report and the footer cannot disagree.

The TUI command list also has `/self-rebuild` (TUI only, while the session is
idle): it rebuilds Siralos with the same build as `siralos self build`,
activates the new build with the same activation as `siralos self activate`,
closes the current session cleanly (restoring the terminal), and opens the
new build in the same terminal with the original arguments. A failed build or
a refused activation prints the path-free typed failure and reopens the last
generation - the Siralos that was already running - in that terminal. The
active conversation thread carries across the restart. Desktop rebuild is
deferred.

### Conversation threads

Ordinary unscoped TUI and `--stdio` sessions keep the exact provider-visible
conversation as a private local thread under
`~/.siralos/threads/v1/<workspace-fingerprint>/<authority-fingerprint>/` and can
resume it when the next session starts in the same workspace, authority, and
provider route. Resuming seeds the conversation history and restores the
transcript read-only; the system prompt, tools, policy, approvals, and
checkpoints are rebuilt fresh, with no automatic provider request and no tool
re-execution. `/new` clears the current conversation (history, pending one-time
approvals, and the failure ledger) and switches to a new thread, keeping
permissions, provider, model, and checkpoints. The store holds no credentials,
endpoints, raw command output, or raw metadata paths, and a credential-shaped
snapshot is refused rather than redacted. Scoped sessions, `/permissions` and
`--permissions`, the desktop app, headless `--print`, evaluation, the harness,
and self-update health probes never read or save threads. The first slice has no
thread picker, `/threads`, `/resume`, titles, search, delete, or export; the
format, retention, and residual notes live in
[THREADS.md](docs/development/THREADS.md) and
[ADR 0047](docs/adr/0047-conversation-thread-persistence.md).

## Configure a workspace

The workspace document is `siralos.toml` at the workspace root, and its
top-level key set is **closed**: exactly `[modules]`, `[context]` and
`[skills]` are accepted. Every other top-level key is refused as unknown, and
the retired `[profile]` table is refused whole with one typed migration
message — modules stay under `[modules.<id>]`, the context control under
`[context]`, and the skill selection under `[skills]` (ADR 0045 S3.3).

The refusal is hard on purpose. The Host's authority is compiled in and no
workspace can express it, so ignoring a stale profile would be _unsafe by
silence_: a document that narrowed `workspace.write` to `deny` would
otherwise run under the Host's Ask rule while its own file claimed to be locked
down.

```toml
context = "live"                         # live | pinned | frozen
skills = []                              # declarative guidance by name, e.g. ["my-skill"]

[modules.rust-outline]
path = "modules/rust-outline"
```

The context control and the skill selection apply whenever `siralos.toml`
validates, whether or not it declares anything else. A malformed value leaves
the whole document unapplied rather than half-applied: an unknown top-level key,
an unknown `[context]` field, an over-long or duplicate skill name, and a
`[profile]` table each refuse it with one typed message. No value from a
refused document is echoed, so a stale credential cannot travel through a
diagnostic.

A workspace cannot declare a capability rule, a provider, a model, a
credential, an endpoint, a protocol, a display name, or a replay flag. Those are
machine-local trusted settings or compiled-in posture, and the document has no
key for them.

A refused document contributes nothing this reader owns: no context control and
no skill selection. Its `[modules.<id>]` declarations are a separate namespace
and still apply — a declaration grants no authority, and the Host gates every
activation.

Selected skills are advertised by name only. Load one for a single turn with
`/skill <name> <task>` in the TUI or `--stdio`, or
`siralos --print "/skill <name> <task>"`; the skill body is not sent on
ordinary prompts.

The provider route lives in your own trusted configuration at
`~/.siralos/config.json`, which sits outside every workspace so no repository
can write it. A workspace cannot declare a provider, model, credential,
endpoint, protocol, model display name, or replay flag: a top-level route key is
refused as unknown, and any `[profile]` table is refused whole. The shape is one
`provider` section (every key optional; `recordReplay` and `replay` are mutually
exclusive):

```json
{
  "provider": {
    "provider": "openai",
    "model": "gpt-4o",
    "credential": "env:OPENAI_API_KEY",
    "endpoint": "https://api.example.com/v1",
    "protocol": "openai-completions",
    "modelDisplayName": "Example Model"
  }
}
```

Credential references come in two forms:

- `env:NAME` (recommended) — resolved from the environment when the provider is
  composed. The resulting credential is retained by the live provider for its
  lifetime, not released after one call;
- `key:VALUE` — a literal token. It works, but it leaves the secret in plaintext
  in the trusted user configuration; prefer the environment.

The credential is never rendered: status lines print `key:***`, and no
diagnostic echoes it. `/reload` re-reads the trusted configuration and
revalidates it before applying a changed route; adding or removing
`moduleApproval` takes effect at the next start.

Selecting the prebuilt `rust_outline` component is separate: the trusted
configuration needs one `moduleApproval` object naming the exact module id,
ABI, and component SHA-256; without it the tool is left out of the session.
Compute that digest from the component file yourself (for example
`Get-FileHash <component> -Algorithm SHA256` on Windows) rather than copying
the workspace manifest, so the approval records bytes you verified out of band.

## Install modules declaratively

Modules are declared under `[modules.<id>]` in the same `siralos.toml`. The
declaration is the desired state: add an entry and rebuild to install, enable,
and (for a component) activate it; delete the entry and rebuild to remove it.

```toml
[modules.godot]
path = "modules/godot"
# digest = "sha256:<64 hex characters>"  # optional; the manifest digest is used
```

The manifest id must match the table id, and the manifest and any named
component are still verified against the manifest digest. At session startup,
and whenever you run `/rebuild`, the Host reads every declaration, stages
changes before touching the old module, and reports per-module failures without
blocking the session. In an ordinary session `/modules` lists the declarations;
it does not claim live lifecycle state. A scoped session with an approved
prebuilt outline instead reports the record it activated and the advisory lock
it verified at startup. Startup activation runs a component's guest `bind` with
an empty Host authority, so a module cannot grant itself a capability.

A declaration may also say how the component's bytes are produced, so the lock
can bind them:

```toml
[modules.rust-outline.build]
recipe = "cargo-vendored/1"
toolchain = "1.97.1-x86_64-pc-windows-gnu"
target = "wasm32-wasip2"

[[modules.rust-outline.build.inputs]]
path = "build/Cargo.toml"
digest = "sha256:<64 hex characters>"

[modules.rust-outline.build.output]
path = "plugins/rust-outline/outline.wasm"
digest = "sha256:<64 hex characters>"
```

`siralos lock` re-reads and hashes every declared input and the output
before writing, and refuses a mismatch with `BUILD_INPUT_DRIFT` or
`BUILD_OUTPUT_DRIFT` rather than writing a lock that describes bytes it did not
see. `/modules` reports the same verdict as an advisory `build:` line. A lock
written before this block existed still loads; a workspace that now declares a
build recomputes as version 4 (the schema this build writes, which carries the
declared Host composition and no profile digest) and reports the lock stale
until it is regenerated
([ADR 0042](docs/adr/0042-declared-build-identity-and-lock-v2.md),
[ADR 0044 §6](docs/adr/0044-lock-schema-v3-host-composition.md)).
The check establishes integrity over declared bytes, not OS-enforced build
control: command execution is permission-only on every platform, so the
preflight is an integrity check rather than a sandbox.

`/rebuild` applies module declarations only. It never reads the workspace
document for authority, never edits `siralos.toml`, and never writes
`siralos.lock`. Lock files, when present, are verified at startup and on
`/rebuild`; the explicit Windows `siralos lock` command is the one writer, and it
recomputes the advisory lock from the module records and the declared builds it
can see. The old `/modules-add`, `/modules-enable`, and `/modules-activate`
commands are removed; the declared `[modules.<id>]` set is the whole module
surface.

## Run it

| Command                                                  | What it does                           |
| -------------------------------------------------------- | -------------------------------------- |
| `npm run siralos`                                        | interactive frontend, debug build      |
| `npm run siralos:release`                                | interactive frontend, release build    |
| `cargo run --locked --bin siralos -- --print "<prompt>"` | one headless turn                      |
| `... --print "<prompt>" --json`                          | the same turn as one structured record |
| `... --print "<prompt>" --cwd <dir>`                     | run against another workspace root     |
| `... --stdio`                                            | interactive stdio frontend             |

Effects that cannot be enforced are reported as a typed `unavailable` before
execution, approval, or cleanup — never after. Approved `write`/`edit`
mutations create their checkpoint automatically first. The `bash` backend is
the deliberate exception: on every platform it is reported as permission-only,
runs only an approved invocation, and claims no isolation. The closed surfaces
are listed in [ARCHITECTURE.md](ARCHITECTURE.md) and [SECURITY.md](SECURITY.md).

## Optional Godot support

Godot support lives entirely in the external module repository
[github.com/CrimsX/siralos-godot](https://github.com/CrimsX/siralos-godot):
that is where Godot projects are statically inspected. This repository
holds no Godot execution or inspection surfaces and no `/godot` or
`/godot-*` command vocabulary to dispatch, so such input takes the
ordinary unknown-command path; the user configuration still accepts the
documented `godot` keys as frozen residue. No engine probe, project
execution, or inspection runner exists here to launch, refuse, or report
`unavailable`.

Siralos does not install Godot, silently enable a module, or acquire a module
merely because `project.godot` exists. The module package and the Godot Engine
installation are separate, explicit concerns.

## Architecture

The product ownership model ([ADR 0036](docs/adr/0036-lean-product-composition-and-extension-model.md))
is:

```text
User Configuration
        |
        v
Siralos Host
        |
        v
Optional Modules
```

- **User Configuration** — the trusted provider route and approvals, plus the
  workspace document's Context, Skills, and Modules
- **Siralos Host** — State, Revision, Capability, Tools, Effects, Evidence; the
  small privileged, non-replaceable kernel
- **Optional Modules** — Tools, future Views, specialized intelligence

The implementation is a three-crate Rust workspace with one direction of
dependency:

```text
siralos-cli → siralos-adapters → siralos-core
```

The Godot module is developed in a separate repository against
`siralos-core`; nothing in this repository depends on it.

`siralos-core` is domain-neutral and depends on no workspace crate.
`siralos-adapters` may depend only on `siralos-core`. `siralos-cli` composes them
and owns the terminal boundary. Orchestration is not a foundational Host layer.

Dependency details live in [ARCHITECTURE.md](ARCHITECTURE.md), and
[docs/architecture/README.md](docs/architecture/README.md) maps subsystems to code.

## Verification

The repository ships one quality gate:

```bash
npm run check
```

It covers formatting, linting, documentation links, documentation truth,
project-context, the identity and public-hygiene ratchets, Rust architecture, the
differential behavioral harness, Rust formatting, Clippy with warnings denied, and
the Rust test suites.

The differential behavioral harness
([ADR 0033](docs/adr/0033-differential-behavioral-harness.md)) is the mechanism
behind behavioral claims: a scenario corpus is run against a pinned oracle and the
Rust candidate, and typed canonical outcome records are compared. Corpus and
scenario digests are checked in, and the harness input is pinned. That is
digest-bound verification evidence, not a claim of byte-identical binaries or
independent reproducibility.

Run only the parity decision:

```bash
npm run check:differential
```

### Compare models (owner-run)

Run one fixed, digest-bound task set through more than one configured
provider/model and print one INFORMATIONAL comparison — evidence only, never a
gate:

```bash
npm run evaluate -- --run first=<workspace-a> --run second=<workspace-b> --out eval.json
```

Each `--run <label>=<dir>` composes a session for that workspace's document and
the trusted user configuration, so the provider, model, and credential are the
route's. This spends the real provider budget, so it is never part of
`npm run check`.

## Documentation

| Document                                                                   | Owns                                                  |
| -------------------------------------------------------------------------- | ----------------------------------------------------- |
| [ROADMAP.md](ROADMAP.md)                                                   | milestone status — the canonical status source        |
| [ARCHITECTURE.md](ARCHITECTURE.md)                                         | dependency ownership                                  |
| [SECURITY.md](SECURITY.md)                                                 | the security contract                                 |
| [ENGINEERING.md](ENGINEERING.md)                                           | implementation rules and validation conventions       |
| [CHANGELOG.md](CHANGELOG.md)                                               | what changed, and what a 1.x release does not promise |
| [docs/development/STABILITY.md](docs/development/STABILITY.md)             | the frozen 1.x surfaces                               |
| [CONTRIBUTING.md](CONTRIBUTING.md)                                         | development setup, checks, scope, and review          |
| [docs/development/PROJECT_CONTEXT.md](docs/development/PROJECT_CONTEXT.md) | development bootstrap                                 |
| [docs/architecture/README.md](docs/architecture/README.md)                 | subsystem-to-code and ADR map                         |
| [docs/adr/](docs/adr/)                                                     | the decision history                                  |
| [docs/requirements/REQUIREMENTS.md](docs/requirements/REQUIREMENTS.md)     | normative requirement registers                       |
| [docs/development/RUST_STYLE.md](docs/development/RUST_STYLE.md)           | the authoritative Rust style guide                    |
| [docs/development/SELF_UPDATE.md](docs/development/SELF_UPDATE.md)         | self build activation, rollback, and swap discipline  |
| [docs/development/THREADS.md](docs/development/THREADS.md)                 | conversation thread storage, format, and retention    |
| [docs/archive/](docs/archive/)                                             | historical records, never guidance                    |

For development work or a new coding-agent session, read [AGENTS.md](AGENTS.md)
and the [project context](docs/development/PROJECT_CONTEXT.md) first.

## Security

The model cannot grant itself authority. Effects are host-controlled, approvals
bind only to exact prepared operations, and missing enforcement fails closed.
Approved command execution is explicitly permission-only on every platform: it
runs with the launching account's filesystem and network access, no isolation is
claimed, and the unapproved path refuses. Repository content, provider output, and tool output
are untrusted data, not policy. Read [SECURITY.md](SECURITY.md) before changing an authority or process
boundary, or before reporting a vulnerability.

## License

Licensed under the [Apache License, Version 2.0](LICENSE). The full text is in
[LICENSE](LICENSE).
