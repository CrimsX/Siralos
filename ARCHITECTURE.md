# Architecture

**What this document owns:** dependency ownership — the crate layout, the
direction dependencies may run, and which components hold which authority.
Other documents own other things and are not restated here:

| Document                                                   | Owns                                           |
| ---------------------------------------------------------- | ---------------------------------------------- |
| [README.md](README.md)                                     | what the product is, and how to run it         |
| [ROADMAP.md](ROADMAP.md)                                   | milestone status — the canonical status source |
| [SECURITY.md](SECURITY.md)                                 | the security contract                          |
| [docs/adr/](docs/adr/)                                     | the decision history                           |
| [docs/architecture/README.md](docs/architecture/README.md) | the architecture index                         |
| this file                                                  | dependency ownership                           |

The TypeScript-era version of this document is archived at
[docs/archive/architecture-typescript-era.md](docs/archive/architecture-typescript-era.md).
It is history, not guidance, and it describes a tree that no longer exists.

## The workspace

The root workspace has exactly three members, and two exclusions:

```toml
members = ["crates/siralos-core", "crates/siralos-adapters", "crates/siralos-cli"]
exclude = ["fuzz", "harness"]
```

- `fuzz/` is nightly-only and must never enter the stable quality gate.
- `harness/` is the differential harness ([ADR 0033](docs/adr/0033-differential-behavioral-harness.md)).
  It is a **separate workspace** with its own `Cargo.lock`, excluded so the
  product workspace stays lean and builds from a
  bare `git clone`.

The Godot module lives outside this repository, in its owner-managed
standalone repository. Nothing in this repository depends on it: the former
`siralos-godot = { path = "../siralos-godot" }` path dependency left with
the siralos-godot decoupling (ADR 0037 option A, executed), and the
`godot-*` differential subjects are retired, not executed.

## Dependency direction

One normative rule, enforced mechanically by
[`npm run check:rust`](scripts/check-rust-architecture.mjs), which fails the
build on any violation:

> `siralos-core` depends on no workspace crate and on no infrastructure or
> module. `siralos-adapters` may depend only on `siralos-core`.
> `siralos-cli` may depend only on `siralos-core` and `siralos-adapters`.

| Crate                      | May depend on                                     | Authority it holds                                                                                      |
| -------------------------- | ------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| `siralos-core`             | nothing                                           | domain-neutral host semantics: contracts, state, transitions, policy, identity, determinism             |
| `siralos-adapters`         | `siralos-core`                                    | infrastructure: filesystem, config, provider transport, process, the permission-only execution boundary |
| `siralos-cli`              | `siralos-core`, `siralos-adapters`                | frontends and presentation only (TUI, stdio, headless)                                                  |
| `harness/` (excluded)      | `siralos-core`, `siralos-adapters`, `siralos-cli` | dev-only verification tooling; never shipped                                                            |
| `siralos-godot` (external) | `siralos-core`                                    | the optional Godot module (no path dependency from this repository)                                     |

No workspace member depends on the external module: the former
`harness → godot` path edge left with the decoupling, and the product
never had one.

A second invariant follows: **`siralos-core` contains no Godot or other
module-specific symbol.** Module intelligence arrives from outside the core,
through the host boundary
([ADR 0034](docs/adr/0034-godot-domain-host-boundary.md),
[ADR 0035](docs/adr/0035-domain-neutral-controlled-runtime-boundary.md)).

## The crates

**`siralos-core`** — domain-neutral host semantics, with no I/O. Its modules
are the host's own vocabulary: `composition` (the provider route, lock, skill
consumption, and context-control decisions), `context` (context control
policies), `determinism`
(the explicit clock, random and ordering ports), `module` (the host boundary
and its capability vocabulary), `identity` (canonical artifact digests),
`language` (language-neutral structural documents and diagnostics),
`projection`, `provider` (provider-neutral request and event types),
`runtime` (supervision, budgets, the failure taxonomy), `task`, `tool`,
and `workspace`.

**`siralos-adapters`** — everything that touches the world: the canonical
workspace root and containment-safe resolution, bounded reads and searches,
configuration parsing, provider transport, process runners, and the
permission-only execution boundary.

**`siralos-cli`** — the `siralos` binary and its frontends. It composes the
coordination seams; it does not own host semantics.

The developer harness (`harness/`, not a workspace member) owns the pinned
context-projection and TUI render records. The archived context graph family
(graph, representation store, scheduler, workspace scan, context session,
and context tools), its benchmark, and its replay cases were retired; no
product crate depended on them, and the live session reads `LastProjection`
instead.

## The model-facing surfaces

The tool surface is the seam the model actually reaches. The live registry is
`workspace.list`, `workspace.search`, `read`, `write`, `edit`, `bash` — exactly
one model-facing read definition. `read` and the legacy `workspace.read`
adapter share the bounded backend and the exact-read path; they part ways on
the unsupported modes. The live `read` schema is exact-only, with the four
inputs `path`, `startLine`, `endLine`, and `mode`; the legacy
`workspace.read` definition survives solely so pinned replay subjects keep
their recorded bytes.

Capability ids — not tool names — are the permission vocabulary:
`workspace.read` governs `read`, `workspace.list`, and `workspace.search`;
`workspace.write` governs `write` and `edit`; `process.execute` governs
`bash`. The compiled-in posture table is the only source of rules (ADR 0045).

`list`, `search`, and `read` are read-only. `write`/`edit` mutate behind
containment, protected paths, revision revalidation, auto-checkpoint, and
per-action approval, and no delete tool exists (D5). `bash` runs the exact
approved invocation on every platform under the permission-only backend
(ADR 0043, slice (c)): the approved command runs with the launching account's
filesystem and network access, no filesystem, network, or process-tree
isolation is claimed, and a backend that cannot run reports typed
`sandbox_unavailable` without spawning. No enforcing backend and no
confinement gate remain. Undo is a user
command (`/undo`, `/undo <id>`,
`/undo --last`), never a model tool. The former context-subsystem opt-in is
gone: the TUI's optional context pane is a host display panel selected in the
UI declaration, not a workspace setting, and it registers no additional
model-facing tools. Permission evaluation is allow / ask / deny
([ADR 0002](docs/adr/0002-provider-neutral-tool-loop.md),
[ADR 0004](docs/adr/0004-sandbox-and-permission-boundary.md)).

The Application Tool Loop pairs one call with one result, and a cancelled tail
stays paired. The projection decides what the model may see; the permission
evaluator decides what it may do. Neither implies the other.

The terminal UI panel host projects the same way: `siralos-core::ui` owns
the declarative component spec/projection seam (feeding only existing
read-only surfaces, never new authority), and `siralos-cli` draws the tab
bar plus 2x2 split through the terminal sanitizer
([ADR 0039](docs/adr/0039-modular-terminal-ui-components.md)). Components
are data the Host renders, not code the model runs.

## Composition

Composition is two documents with different authority. The **workspace
document** (`siralos.toml`) has a closed top-level key set — `[modules]`,
`[context]`, `[skills]` — and no authority vocabulary at all; the retired
profile table is refused whole (ADR 0045 S3.3). The **trusted user
configuration** (`~/.siralos/config.json`) holds the provider route, the module
approval, and the review provider. `siralos.lock` resolves the portable
identities the Host can see, and is advisory.

A **Module** is the only optional executable extension package type
([ADR 0037](docs/adr/0037-module-composition-and-godot-decoupling.md)). A
module may contribute Tools, Views, and specialized development
intelligence — never a separate package ecosystem. Every `[modules.<id>]`
entry is desired state; the Host applies it at startup and on `/rebuild`,
staging replacements before removing the old module
([ADR 0040](docs/adr/0040-declarative-module-application.md)). Skills are
declarative, digest-bound model guidance holding **no authority**.

## Command execution and enforcement

`SandboxBackend` owns execution capability. Since ADR 0043 slice (c) there is
no enforcing backend and no confinement gate: the permission-only backend is the
only executing path on every platform, an approved command holds the launching
account's filesystem and network access, and no filesystem, network, or
process-tree isolation is claimed. A backend that cannot run reports a typed
unavailable state and spawns nothing — a skipped check is never a pass, and no
availability claim is made on behalf of a mechanism that no longer exists.
[SECURITY.md](SECURITY.md) owns the contract; this document claims only the
ownership.

## Verification

The differential behavioral harness
([ADR 0033](docs/adr/0033-differential-behavioral-harness.md)) is the mechanism
by which behavior claims are checked: a scenario corpus, run against a pinned
oracle and the Rust candidate, with typed canonical outcomes compared. Corpus
and scenario digests are checked in. Rust is the sole source of truth
([ADR 0032](docs/adr/0032-rust-migration-and-siralos-rename.md)); the
TypeScript-era oracle is retained only as digest-bound evidence.

## Fail-closed posture

Several surfaces intentionally report a typed `unavailable` and perform no
filesystem mutation or process launch: workspace delete application, private
run-directory creation or cleanup, Git inspection, and the `node-script`/`npm-script`
command runners. Checkpoint creation
happens automatically on the approved `write`/`edit` path, with
capacity-driven pruning.

Two surfaces that used to sit here are live behind their own gates. `bash`
runs the exact approved invocation on every platform under the permission-only
backend (ADR 0043, slice (c)), which claims no isolation: approval is the
authority, the approved command holds the launching account's filesystem and
network access, and a backend that cannot run reports typed
`sandbox_unavailable`. Undo is a user command:
`/undo`, `/undo <id>`, and `/undo --last` restore verified `write`/`edit`
preimages byte-exactly behind an explicit confirmation, and the model gets no
undo tool.

**Why they are closed is a ported-parity decision, not a language limitation.**
The Rust implementation was ported to byte-match a frozen TypeScript oracle that
also lacked an identity-bound commit primitive, and the corpus **pins that
outcome** —
[tests/differential/corpus/workspace-apply.apply-unavailable.json](tests/differential/corpus/workspace-apply.apply-unavailable.json)
and
[tests/differential/corpus/workspace-prepare.unavailable.json](tests/differential/corpus/workspace-prepare.unavailable.json)
are among the scenarios asserting it. Reopening one is therefore a deliberate,
reviewed oracle amendment, never a code change alone.

Do not weaken this posture with another pathname recheck, hashing window,
private filename, patch, comment, or documentation claim. A capability becomes
available only when its security property is mechanically enforceable and
covered by adversarial tests.

## Not committed

Persistence, multi-agent machinery, general Hooks, TaskGraph, workflow engines,
marketplaces, and automatic acquisition are **not committed**
([ADR 0036](docs/adr/0036-lean-product-composition-and-extension-model.md)).
The lean model is deliberate: sophistication belongs in declarative
configuration, Skills, and explicitly installed Modules.
