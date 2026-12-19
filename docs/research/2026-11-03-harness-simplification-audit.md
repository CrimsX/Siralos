# Harness simplification audit

Research date: 2026-11-03. Source baseline: `07ee812` (provenance, not a
milestone-completion claim). Analysis only; no proposed removal has been
applied, except the two extractions recorded in
[Phase 1 extraction dispositions](#phase-1-extraction-dispositions) below.

Additional proposals under review: simplify the memory-like context system, and
consider replacing the OS command sandbox with a harness-enforced permission
whitelist. Neither is an approved implementation decision; execution policy has
not changed. The assessment below distinguishes their merits and tradeoffs.

Later clarification is captured in the
[overhaul phase plan](2026-11-04-overhaul-phases.md): the package/build/composition
format is central, and per-file Read/Edit controls must govern all advertised
access routes. The trusted unsandboxed option discussed in section 13 would
weaken that file-control promise for child processes, even for a trusted
repository; it is a different product contract, not the current recommendation.
The later plan's conditional backend replacement and useful-plugin proof take
precedence over earlier removal options here.

**Judgment: the repository contains substantial excess architecture relative to
its live coding loop. The strongest evidence is disconnected product code and
duplicated behavior, rather than the existence of security checks or many tests.**

The live implementation is a provider/tool loop with configuration, bounded
workspace tools, approval, checkpointing, terminal presentation, and optional
context/module composition. Around it sits a much broader vocabulary of task
workflows, planning, executor briefs, runtime simulations, research, knowledge,
and migration replay. Much of that broader vocabulary has no current product
caller. The repository also makes developers load historical guidance that
contradicts its present implementation.

My recommended direction is to keep the working loop and make its retained
guarantees explicit, extract compatibility-only implementation from product crates, and
then retire historical obligations deliberately. Simplify optional features
where their observed benefit does not cover their maintenance cost. A rewrite
would discard useful enforcement code while leaving the product-scope question
unresolved.

**1. There are two different meanings of the original vision.**

The earliest repository instructions describe a Godot engine agent harness and
ask for a real Godot project scaffold. This is directly recoverable with:

```powershell
git show a10596a:AGENTS.md
```

[ADR 0001](../adr/0001-modular-monolith.md#L15) also starts from a Godot
development harness, with a wider future including UI and orchestration.
[ADR 0036](../adr/0036-lean-product-composition-and-extension-model.md#L34)
later deliberately adopts a provider-neutral, domain-neutral coding harness.
It budgets one CLI, one primary loop, three initial crates, declarative Skills,
and optional executable Modules. Its decision tree says sophistication should
move into configuration, guidance, or optional execution before expanding the
Host. [ADR 0037](../adr/0037-module-composition-and-godot-decoupling.md) later
unifies the module vocabulary and separates Godot ownership.

Consequently, moving away from Godot-first was a strategic decision. Reducing
redundancy will not by itself return the product to Godot-first. The better
supported implementation criticism is that the accepted small-Host vision has
not been applied consistently to the code retained inside that Host.

**2. Repository scale, measured rather than inferred.**

These are tracked-file physical line counts: tests, comments, and blank lines
are included. They measure maintenance/navigation surface, not production
instruction count, binary size, or runtime overhead. Local `.agents` skills,
build outputs, dependencies, and untracked `.reasonix` content are excluded.

| Surface                             | Files | Physical lines |
| ----------------------------------- | ----: | -------------: |
| Core Rust source                    |   143 |         69,777 |
| Adapter Rust source                 |    65 |         45,217 |
| CLI Rust source                     |    37 |         36,048 |
| Excluded Rust harness source        |    25 |         32,093 |
| Differential JavaScript modules     |    19 |         10,953 |
| Tracked documents under `docs/`     |   337 |         30,383 |
| Wayfinder subset of those documents |   277 |         16,422 |

Four concrete compatibility-oriented groups reviewed below span 24,051 lines
across 35 Rust files: task/planning/executor; four unavailable runtime features;
research/reference/knowledge/instructions/doctor/commands; and historical
security profiles. This is a candidate extraction surface, **not a promise to
delete 24,051 lines**. Shared dependencies and tests require classification.
Moving code to the harness changes product ownership, but does not reduce total
repository maintenance until the historical behavior is retired.

A simple reproduction for the source census is:

```python
import pathlib
import subprocess

files = subprocess.check_output(["git", "ls-files"], text=True).splitlines()
for prefix in (
    "crates/siralos-core/src/",
    "crates/siralos-adapters/src/",
    "crates/siralos-cli/src/",
    "harness/src/",
):
    paths = [pathlib.Path(f) for f in files if f.startswith(prefix) and f.endswith(".rs")]
    print(prefix, len(paths), sum(len(p.read_bytes().splitlines()) for p in paths))
```

**3. Prioritized removal and simplification candidates.**

| Priority       | Candidate                                                               | Proposed disposition                                                                                                                 | Confidence / main constraint                                                                  |
| -------------- | ----------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------------- |
| First          | Duplicate `read` / `workspace.read` exposure                            | Keep one live definition; preserve the old name in replay support if required                                                        | High: same backend, capability, schema, and outcomes                                          |
| First          | Frozen command catalog and production-public test fakes                 | Move into the excluded harness/test support                                                                                          | High: explicit historical purpose and harness callers                                         |
| First          | Mandatory historical bootstrap and contradictory current docs           | Shorten current discovery; archive completed planning guidance                                                                       | High: directly contradictory instructions exist                                               |
| Done (Phase 8) | Task/planning/executor cluster                                          | Extracted to the harness; the standalone Godot module at `c8777b1` was checked and imports none of it                                | Resolved                                                                                      |
| Done (v93)     | Visual/interaction/QA/profiling decision frameworks                     | Retired with their four differential subjects; no live feature callers                                                               | Resolved                                                                                      |
| Next           | Knowledge/reference/research/doctor and historical policy tables        | Extract replay-only implementation and fakes                                                                                         | High on current local callers; preserve shared live helpers                                   |
| Next           | Unused public core surface                                              | Withdraw or delete confirmed unused internals in cohesive changes                                                                    | Existing compiler-backed repository sweep; needs a fresh consumer build                       |
| Review         | Memory-like context system                                              | Strong simplification candidate: assess history, retrieval, summaries, caches, persistence, injection, provenance, and user controls | Keep bounded explicit context; larger scheduler/graph needs demonstrated task value           |
| Review         | Permission whitelist as replacement for OS sandboxing                   | Conditional: useful for a trusted local assistant; keep OS enforcement if untrusted-code containment remains a requirement           | Harness authorization cannot restrict an approved process's own filesystem/network operations |
| Product choice | Mandatory Wasm runtime                                                  | Consider an optional product build, or defer it until a useful guest integration is demonstrated                                     | ADR 0034 decision and external module compatibility must be considered                        |
| Product choice | Custom panels and Host-specific clock feed                              | Retain only the presentation functionality actually used; stop optional behavior expanding the Host                                  | Owner-authorized feature, so this trades away capability                                      |
| Later          | Advisory lock, repeated session configuration, provider parsing overlap | Consolidate around the existing session/protocol seams                                                                               | Live behavior and credential-route guarantees must survive                                    |

**4. The task/planning/executor framework is the largest clear mismatch.**

The cluster occupies 22 Rust files / 14,152 lines including tests.
[TaskRuntime](../../harness/src/task/runtime.rs#L502),
[PlanningFlowState](../../harness/src/planning/flow.rs#L102), and
[compile_executor_brief](../../harness/src/executor/brief.rs#L176)
are exercised by the differential harness, benchmarks, and tests. Searching
production CLI/adapters finds no imports of these subsystems. Their mutual
references do not establish a live product caller.

The live application has its own smaller
[turn state machine](../../crates/siralos-core/src/tool/session.rs#L848).
It emits `ResponseCompleted` when a collected turn has no tool calls
([source](../../crates/siralos-core/src/tool/session.rs#L760)). The separate
[task completion gate](../../harness/src/task/runtime.rs#L1327)
checks workflow acceptance evidence; it is not wired into that live loop.
Response completion and authoritative task completion are different claims.

[ADR 0036's planning rule](../adr/0036-lean-product-composition-and-extension-model.md#L605)
explicitly warns against retaining a permanent planning subsystem merely to
mirror TypeScript. The present
[planning policy](../../harness/src/planning/policy.rs#L146)
even retained Godot scene/resource classification in the core, now in the harness. Historical replay is
a more accurate home for this logic than the domain-neutral product kernel.

Recommendation: move the legacy task/planning/executor graph into harness
compatibility ownership, preserving exact observed outcomes. Keep the live
conversation state, revision bindings used by approval, identity primitives,
and effect enforcement. If product planning is desired, start with a plain
plan artifact or Skill; do not connect this dormant framework merely to justify
its existence.

The deletion test favors extraction: removing this cluster from ordinary
product ownership need not push equivalent complexity into live callers,
because those callers currently do not use it. Whether external module code
uses its public Rust interfaces remains unknown in this audit.

**5. Several runtime features implement refusal contracts, not executable
product functionality.**

These four files span 2,042 lines including tests:

| Feature        | Direct evidence                                                        |
| -------------- | ---------------------------------------------------------------------- |
| Visual capture | primitive predicate was always false (module retired from the harness) |
| Interaction    | primitive predicate was always false (module retired from the harness) |
| QA workflows   | primitive predicate was always false (module retired from the harness) |
| Profiling      | primitive predicate was always false (module retired from the harness) |

Their public decision functions were called only by the retired harness
subjects and tests; the runtime evidence contracts were removed from the
harness with those subjects in the later retirement. The related
[generic runtime execution table](../../crates/siralos-core/src/runtime/execution.rs#L64)
also has a permanently absent launch primitive, and its adapter forwarded the
decision rather than launching a process (the zero-caller adapter module was
deleted in the redundancy cleanup).

The actual [BashTool](../../crates/siralos-adapters/src/tool/bash_tool.rs#L22)
uses the separate `runtime::sandbox` seam and an enforcing backend. That live
path supplies a real confinement guarantee. The permission-only alternative is
evaluated in section 13; it is not an agreed replacement and must not be deleted
incidentally with replay code. This is
a useful example of two generations of architecture
coexisting: a broad historical runtime model and a concrete present execution
path.

Recommendation: move the historical decision frameworks into replay tooling
or explicitly defer them. If a user-visible operation still needs an
unavailable response, retain a small truthful refusal at that interface. Do not
enable an unsafe primitive to make an old framework appear complete. No
generic replacement workflow engine is needed.

**6. Historical product vocabulary and verification fixtures belong in tooling.**

The [frozen command table](../../harness/src/replay_commands.rs#L1)
explicitly states that no product crate reads it. Its 51 commands reproduce two
historical subjects. The
[interactive command catalog](../../crates/siralos-cli/src/interactive/commands.rs#L70)
is the real user interface. These tables have different responsibilities; merging
them would introduce historical commands into the product. Move the frozen
table into the harness instead.

The knowledge/reference/research/instructions/doctor/commands group plus the
two reference/research adapters spans eight files / 7,464 lines. Examples of
harness-oriented entry points include the `KnowledgeCoordinator` (then in the
core knowledge module, retired with it),
[instruction resolution](../../crates/siralos-core/src/instructions.rs#L305),
and [ReferenceRegistry](../../crates/siralos-core/src/reference.rs#L971).
The CLI does not import these modules. Their current local consumers are
historical subjects and tests.

The clearest first extractions are explicitly fake implementations shipped as
public product definitions:
[FakeGodotDocsSource](../../crates/siralos-adapters/src/research.rs#L649),
[FakeRepositorySource](../../crates/siralos-adapters/src/research.rs#L811), and
[FakeRepositoryBackend](../../crates/siralos-adapters/src/reference.rs#L75).
These are useful verification adapters; that is their proper role and home.

The historical [security profile table](../../crates/siralos-core/src/security.rs#L1)
is another 393 lines. Its own documentation says it mirrors the old concrete
policy graph and owns no second authority system. Move the replay table, while
retaining live `tool::permission`, one-time approvals, and profile narrowing.

Similarly, the proposal/workflow/release functions in
[evolution](../../crates/siralos-core/src/evolution.rs#L530) are harness-oriented.
The actual [evaluation runner](../../crates/siralos-cli/src/evaluation.rs#L247)
has real callers and uses evaluation corpus/types. Keep useful evaluation
tooling. The live `/evolve` command is currently a
[static discovery listing](../../crates/siralos-cli/src/interactive/commands.rs#L100),
so its discoverability benefit should be judged separately from maintaining an
unused execution model behind it.

The determinism vocabulary also extends beyond the live product: concurrent
result normalization and lease evaluation in
[decisions](../../crates/siralos-core/src/determinism/decisions.rs#L512)
have only local test callers; retry classification additionally has a
historical harness caller. Discovery, ownership, environment, and reproducibility
contracts deserve the same consumer classification before extraction. Keep
the live clock, provider recording, replay-store integrity, and bounded replay
implementation. These are different responsibilities despite sharing a name.

Language contracts need selective treatment. The context scanner actually uses
the language summary constants, and frontend/provider paths use bounded text
helpers. Moving unsupported language-query models may be sensible; deleting
the whole language module would remove shared live behavior. Identity, generic
provenance, and workspace containment similarly cross multiple real callers.

**7. One read operation is projected twice, including unsupported modes.**

[Session composition](../../crates/siralos-cli/src/interactive/session.rs#L752)
registers both `WorkspaceReadTool` and `ReadTool`.
[ReadTool's documentation and implementation](../../crates/siralos-adapters/src/tool/workspace_tools.rs#L211)
state that it has the same backend, capability, and outcomes as
`workspace.read`; only the projected definition differs. Both call
`execute_read`. This is demonstrable redundancy with a direct product cost:
the model receives two equivalent schemas and names.

Both descriptions also advertise GDScript structural/summary extraction.
The [read implementation](../../crates/siralos-adapters/src/workspace/read.rs#L306)
returns unsupported dispositions for those modes, including the statement that
GDScript extraction belongs to the external module.

Recommendation: expose one read name to the live model, with the modes that
actually work. Keep historical aliases and result wording in compatibility
support where required. Retain bounded exact reads, source revisions, and the
shared containment implementation. A model-visible schema amendment needs
regression evidence; no frozen record should be silently edited.

**8. Review the memory-like context system, including its broader data lifecycle.**

> **Historical analysis.** The archived graph/scheduler family assessed in this
> section has been retired. The section remains the reasoning trail; the live
> projection, controls, and TUI render paths are current.

The memory/context review should cover more than the graph scheduler. Inventory the
host-owned conversation history, working-set snapshots, summaries, projected
evidence caches, Skills/instruction inputs, knowledge/reference contracts, and
persisted replay observations. Establish which are current model context,
which are derived retrieval data, which persist across sessions, and which exist
only for historical replay. A replay recording is not automatically learned
memory or trusted guidance.

For each source, trace what is retained, who supplies it, its authority class,
how it reaches a provider request, its budget and freshness rules, and the user
controls to inspect, exclude, reset, or remove it. Check duplicate storage,
stale summaries, silent carryover, and whether each extra representation
improves a representative coding task relative to explicit search/read.

[ADR 0036's Memory rule](../adr/0036-lean-product-composition-and-extension-model.md#L387)
explicitly rejects first-class ambient Memory and allows future persistent
information as a provenance-bearing Context source. Review that intended model
against the actual
[conversation history](../../crates/siralos-core/src/tool/session.rs#L1084),
context session (retired with the archived family), and
[replay-store adapter](../../crates/siralos-adapters/src/replay_store.rs#L1).
The target is a small, explicit, inspectable context path; this item does not
assume a persistent learned-memory subsystem already exists.

Assessment: this is a strong simplification candidate. Keep bounded recent
history, explicit project/Skill inputs, and inspectable request projection.
Judge the larger retrieval/scheduler implementation against simpler explicit
search/read on actual coding tasks. Persisted learned memory should be added
only for a demonstrated cross-session need, with visible provenance and user
control; creating a new memory manager would add another unproven layer.

The graph, representations, scheduler, metrics, scan, session wiring, and
context tool/event modules together span 10,493 source/test lines across 14 files.
This is separate from the ordinary request projection implementation. The
archived family, its benchmark, and its replay cases were retired; the live
projection, controls, and TUI paths remain.

There is an immediate composition gap: the tools require `context.read`
(capability, retired with the archived family), but
[session_host_rules](../../crates/siralos-cli/src/interactive/config.rs#L485)
grants only `workspace.read`, `workspace.write`, and `process.execute`.
[Missing rules deny](../../crates/siralos-core/src/tool/permission.rs#L153),
and [denied tools are hidden](../../crates/siralos-core/src/projection/visibility.rs#L246)
from provider requests. A profile cannot fix this by requesting more authority:
[composition refuses widening](../../crates/siralos-core/src/composition.rs#L1709).
Thus the ordinary composed session can construct and list the context tools,
but does not make them callable by the model. This is a source-path finding;
no fresh executable reproduction was possible during the audit.

Even putting that gap aside, the opt-in data path is narrower than its
abstractions suggest:

- Startup scan binding (retired with the archived family)
  creates Source/Decision nodes and an empty edge list. Six graph relationship
  kinds exist, but this producer supplies no relationships.
- The same binding leaves each graph node's summary empty. L1 excerpts are
  written into a separate representation store, while
  context search (retired with the archived family)
  matches the graph node's summary/id. For these startup-produced nodes it
  therefore matches paths/ids, rather than the stored file excerpts.
- Workspace context construction (retired with the archived family)
  creates identity and summary levels. The tool schema advertises five levels,
  while this producer populates only two.
- Tool registration (retired with the archived family)
  clones immutable startup snapshots. Later ticks update the session working
  set and metrics, but do not replace those registered snapshots.
- [Demand driving](../../crates/siralos-cli/src/interactive/session.rs)
  observes context tool results after the turn and calls `drive_tick`.
  drive_tick (retired with the archived family)
  assembles context and records metrics. That assembled result is not inserted
  into the next provider projection on this path. If the tools were deliberately
  authorized, their content would reach the model through explicit tool results,
  rather than this assembled working set.
- The ordinary
  [projection configuration](../../crates/siralos-cli/src/interactive/session.rs)
  provides system instructions and selected Skills. It is the implementation
  responsible for bounding and inspecting actual provider requests.

Explicit context search/inspection can be useful. The current composition does
not establish that usefulness for the live model, and its graph scheduler, tier
transitions, and assembly machinery do not currently improve the provider
request through this path.

There is counterevidence to a blanket removal: the repo has deterministic
retrieval benchmarks and corrected comparisons. In particular,
[The Corrected-Baseline Re-Gate](../wayfinder/decisions/87-corrected-baseline-regate.md)
explicitly limits its claim to selective structured retrieval versus maximal
source dumping; it does not prove every expansion policy or end-to-end coding
task benefit. The initial benchmark result alone would be an unfair basis for
judgment because later decisions change the comparison and record why.

Recommendation: keep inspectable actual request projection. For the optional
retrieval subsystem, decide whether it remains a product feature before adding
more machinery or deliberately changing authority. Compare a small bounded
file index plus explicit search and read against the intended retrieval
behavior on representative coding tasks.
Remove unused graph relationships, representation levels, and tier/assembly
machinery if that simpler path preserves the demonstrated benefit. Keeping
retrieval as an opt-in experiment is also defensible. Do not build a universal
reactive graph to fill the unused abstractions.

**9. Executable Modules are a strategic cost; they currently deliver less than
their architecture implies.**

The core/adapters module source spans 7,079 lines including tests, before WIT,
conformance tests, guest fixtures, and build tooling. The adapters unconditionally
depend on [Wasmtime and Wasmtime-WASI](../../crates/siralos-adapters/Cargo.toml#L12).
This cost is present in the product dependency graph even with zero modules
installed.

A traversal of the checked-in Cargo.lock graph, removing workspace dev-dependency edges,
found 372 reachable package identities across all platform edges, of which 77
were exclusive to the Wasmtime roots. This is a lock-graph calculation, not a
Cargo-validated active-target graph, binary-size attribution, or build-time
measurement. Full Cargo metadata resolution was unavailable in this environment.

Component module declarations are genuinely installed/activated by
[the live frontend](../../crates/siralos-cli/src/interactive/modules.rs#L325).
Spec-only declarations install and enable without a component activation.
Activation runs guest initialization and
[bind](../../crates/siralos-adapters/src/module/host.rs#L519); this is real
executable behavior, even before a later semantic query.
However, this CLI does not call guest `query` or `request_effect`; those semantic
calls are exercised by
[conformance tests](../../crates/siralos-adapters/tests/domain_conformance.rs#L235).
The [WIT result](../../crates/siralos-adapters/wit/module-abi.wit#L25) is a narrow
semantic query record, not a dynamic provider-tool definition interface.
The live registry is constructed separately, before module application.

Recommendation: decide whether executable guest intelligence is needed for the
next real user workflow. If it is, preserve containment and finish a small useful
integration. If it is not, consider making the runtime optional in product
builds or deferring its ordinary product ownership while keeping conformance
evidence. Declarative Skills and module panel specs do not by themselves justify
a mandatory executable runtime.

This reopens a measured [ADR 0034](../adr/0034-godot-domain-host-boundary.md)
choice; it is not an incidental cleanup. The external Godot repository was not
audited, and its consumption of public core interfaces must be checked before
withdrawing them. If untrusted guest execution remains, its capability, fuel,
memory, output, and import restrictions are essential.

**10. Custom terminal composition has started moving optional behavior into
the Host.**

Panels are a live, owner-authorized product feature under
[ADR 0039](../adr/0039-modular-terminal-ui-components.md). There is no basis to
label the whole TUI redundant: transcript rendering, approval, cancellation,
model selection, and context visibility support ordinary usage.

The optional custom-panel subsystem is a different decision. UI core specs,
feed resolution, frontend authoring, panel rendering, and status strips alone
span 3,873 lines including tests, excluding shared forms/worker changes. It
adds another document, validation vocabulary, authoring commands, lifecycle
rules, and snapshot refresh behavior.

The [time.window amendment](../adr/0039-modular-terminal-ui-components.md#L100)
is a concrete example of downward specialization: to support the third-party
`deepseek-hours` pure-data module, a schedule/calendar/countdown feed was added
to the Host's closed feed enum. The ADR explicitly says the feed is product code
while the module remains a user artifact. Every future unsupported view could
repeat that pressure.

Recommendation: keep a useful terminal transcript, approvals, and concise
status/context inspection. Decide whether custom dashboards and in-app panel
authoring earn their cost. Remove the special schedule feed if it is not a core
use case, or keep it an explicitly optional feature. Do not respond by building
a general widget platform or hook engine. Removing live panels would be a
product tradeoff, not a behavior-preserving refactor.

**11. Several live seams can become deeper without adding new layers.**

The [SessionComposition interface](../../crates/siralos-cli/src/interactive/session.rs#L81)
exposes a large collection of application, provider, profile, module, replay,
context, metrics, credential, and reload state. Its
[construction leaks the provider and registry](../../crates/siralos-cli/src/interactive/session.rs#L1199)
to obtain long-lived borrows. The
[evaluation runner](../../crates/siralos-cli/src/evaluation.rs#L247) composes a
session per target, so this lifetime workaround is not limited to a theoretical
single process-lifetime interactive session. No growth measurement was made.

Recommendation: after removing unused features, let the existing application
session own its provider and immutable registry, or otherwise make their
lifetime ownership explicit. Hide composition/reload bookkeeping behind that
existing session interface. This concentrates complexity and improves locality;
another SessionManager/Coordinator wrapper would only add a layer.

The provider family contains genuine protocol variation. Named OpenAI/Anthropic
routes and generic endpoints are all live.
[Registry construction](../../crates/siralos-adapters/src/provider/registry.rs#L183)
rejects endpoint/protocol overrides on named providers to avoid redirecting
credentials. Preserve that property. The existing
[HTTP pipeline](../../crates/siralos-adapters/src/provider/pipeline.rs#L1)
already shares substantial bounded transport/error handling. Further
consolidation should target repeated protocol parsing/recording paths, including
[replay body conversion](../../crates/siralos-adapters/src/provider/replay.rs#L925),
without treating distinct routes as interchangeable.

The [lock adapter](../../crates/siralos-adapters/src/lockfile.rs#L1) says no
production path writes a lock: its future authoring operation is unimplemented.
The live [verification](../../crates/siralos-cli/src/interactive/profile.rs#L65)
is advisory and binds authority/modules, intentionally excluding provider/model
routing. Recommendation: make this limited purpose clear, and defer the unused
writer if locking is not a current workflow. A real portable dependency lock is
valuable when externally resolvable inputs actually exist; the present
advisory file should not be described as full run reproducibility.

Do not delete the worker/message seam simply because it is substantial. The
[worker relay](../../crates/siralos-cli/src/interactive/worker.rs#L14) keeps
terminal input, repaint, interruption, and approvals responsive while provider
I/O blocks. Multiple frontends and real transports make this a real seam.

**12. Documentation and migration obligations are an architectural cost.**

The required Wayfinder map is 139,116 bytes in 246 physical lines; its longest
line is 11,397 characters. It contains an accumulated old status paragraph
mixing OPEN/complete and FUTURE/landed statements. Its Destination still
describes the old R7.5-to-retirement decision route. The project bootstrap is
another 41,682 bytes. Loading these is part of normal development instructions.

This cost produces demonstrable incorrect guidance:

| Current guidance                                                    | Present source contradicting it                                                                                                               |
| ------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------- |
| README says the product does not launch model-requested commands    | [session chooses and registers BashTool](../../crates/siralos-cli/src/interactive/session.rs#L786), with platform-specific enforcement limits |
| Architecture/stability say exactly three read-only defaults         | [session registers duplicate read and mutation/execution tools](../../crates/siralos-cli/src/interactive/session.rs#L752)                     |
| Architecture says undo is not wired                                 | [user undo invokes apply_undo](../../crates/siralos-cli/src/interactive/undo.rs#L299)                                                         |
| Roadmap's post-1.0 text defers mutations                            | Its current alignment ledger and live mutation adapters describe their implementation                                                         |
| Architecture index says mutations have no Rust counterpart          | [Rust mutation tools exist](../../crates/siralos-adapters/src/tool/mutation_tools.rs#L1)                                                      |
| Roadmap's externalization paragraph retains a Godot path dependency | [current dependency ownership](../../ARCHITECTURE.md#L35) and Cargo manifests have no such dependency                                         |

Sources of the outdated claims:
[README](../../README.md#L79),
[Architecture](../../ARCHITECTURE.md#L91),
[Stability](../development/STABILITY.md#L12),
[Architecture index](../architecture/README.md#L59), and
[Roadmap](../../ROADMAP.md#L939).

Recommendation: keep a short current bootstrap, one current architecture map,
one current milestone ledger, and the security contract. Keep ADRs as decision
history and archive completed ticket/map guidance outside ordinary discovery.
There are 98 Wayfinder tickets and 178 decisions, with 52 matching filenames;
matching names do not prove matching content. Some evidence links are
digest-bound, so change navigation first and preserve immutable historical
references deliberately.

[The existing unused-surface sweep](../../ROADMAP.md#L694) already records 40
public functions unused by library builds, including 15 declaration-only
functions, plus 20 unused constants and unused members across 17 types. These
are recorded findings, not fresh compiler results from this audit. The same
ledger explains why re-exports, inferred types, feature builds, and the external
module defeat naive identifier counting. Resolve the explicit public-surface
decision rather than preserving every `pub` indefinitely.

The migration system also creates recurring update obligations: a display
change may require expectation refreshes, corpus stamps, negative guard
refreshes, and the reachability stamp. Post-freeze expectations are
candidate-authored regression evidence, not an independent implementation.
Preserve that distinction. Keep the frozen oracle immutable; move
compatibility-only code to tooling first, and then retire obsolete scenarios
through explicit amendments with replacement coverage for current behavior.

Do not rewrite the roughly 11,000 lines of JavaScript differential tooling just
to eliminate Node. That exchanges one maintenance burden for a migration.
Likewise, do not erase adversarial tests to improve a line-count metric.

**13. Review replacing OS sandboxing with a harness permission whitelist.**

Assessment: permission whitelisting is sensible for harness authorization;
removing OS confinement is a conditional product choice. It would reduce
backend provisioning, version/probe/platform complexity and could simplify a
local assistant for trusted repositories. The existing sandbox also enforces
properties the permission evaluator does not, so it is not redundant machinery.

The decisive question is the product's trust model. A trusted local assistant
can approve an invocation and let it run with the user's OS access. A harness
that promises containment while executing untrusted repository code still needs
an OS enforcement mechanism. No decision to adopt either posture has been made
by requesting this review.

Whitelisting command names is insufficient for a general coding harness:
interpreters and build/test runners execute further code, and that code can
open files or make network requests directly. A permission on the initial Tool
call cannot intercept those operations. Attempting to infer and police every
such effect with shell-string matching would create a fragile new security
subsystem and defeat the simplification goal.

Recommendation: simplify around the existing Allow/Ask/Deny evaluator and
exact-action approvals. Consider removing the OS backend only if the product
explicitly adopts trusted execution with normal user-level process access.
If untrusted-code containment remains a product requirement, retain OS
isolation and reduce its integration surface instead. Benchmark/build savings
from either option remain unmeasured.

If the permission-only option is selected, its design should cover:

- Reuse the existing
  [Allow/Ask/Deny permission evaluator](../../crates/siralos-core/src/tool/permission.rs#L153)
  and [exact-action approval ledger](../../crates/siralos-core/src/tool/approval.rs#L1).
  Specify explicit whitelist rules for tool operations, file scopes, and command
  invocation; unmatched requests deny. Workspace profiles and model output cannot
  broaden Host rules. Define when a matched rule permits execution and when it
  requires confirmation, without introducing a second general policy engine.
- Define command matching at the actual execution seam: executable, arguments,
  working directory, and allowed environment. The current
  [BashTool](../../crates/siralos-adapters/src/tool/bash_tool.rs#L35)
  invokes `sh -c` or `cmd /c` with arbitrary command text. Whitelisting the shell
  executable or a text prefix does not constrain the commands inside it.
  Decide whether general shell/code execution remains available through an
  explicit broad permission, or commands become structured, limited invocations.
- Separate what the harness can check from what an approved process can do.
  Harness-mediated file tools can retain containment/protected-path checks;
  an approved child program can perform its own file/network operations without
  calling those tools. Under a permission-only model, approved programs and
  repository code run with the launching account's OS access. Do not claim
  filesystem or network isolation for those processes.
- Remove the process sandbox backend/probe/canary/settings machinery, pinned SRT
  dependency/setup, sandbox-specific platform claims, and corresponding CI
  provisioning once the replacement is verified. Review
  [SandboxBackend](../../crates/siralos-core/src/runtime/sandbox.rs#L234),
  the enforcing backend (a module under `crates/siralos-adapters/src/process/`, since this audit's
  recommendation was executed: **deleted 2026-11-28**, ADR 0043 slice (c), so that module path no
  longer resolves),
  [session backend selection](../../crates/siralos-cli/src/interactive/session.rs#L786),
  and backend-specific test/corpus expectations as one coherent change.
- Retain independent controls that still serve the new model: one-time approvals
  where required, explicit environment construction, bounded output, timeout,
  cancellation and process cleanup, terminal sanitization, checkpoint/undo for
  harness file mutations, and an audit of permitted/refused invocations. Decide
  any changed process-tree guarantees explicitly rather than assuming the old
  sandbox implementation will continue providing them.

Implementation of that option would need to reconcile
[the security contract](../../SECURITY.md#L17),
[ADR 0038](../adr/0038-default-mutable-execution-tools.md), profile wording,
platform expectations, and behavioral evidence with this new trust model.
The existing frozen oracle remains immutable; change its execution set or
replacement expectations through the established disclosed amendment process.
This item targets the command/process sandbox; executable Module containment is
the separate module decision in section 9.

**14. What the smaller product should retain.**

```text
Profile + selected Skills + user prompt
                  |
                  v
        one application session
                  |
      bounded request projection
                  |
        provider <-> tool loop
                  |
    Host permission + exact approval
                  |
   bounded read / checkpointed write
      / permission-checked command
                  |
    observed results + user transcript
```

Keep the three-crate dependency direction. Keep one callable Tool abstraction,
one permission evaluator, exact-byte/revision identity, workspace containment,
protected behavioral configuration, atomic writes, checkpoints/confirmed undo,
bounded/cancellable streams, terminal sanitization, and truthful execution
permissions and limitations. Whether command execution also requires OS
isolation depends on the open product choice in section 13. Keep the distinction
between declarative guidance and execution
authority. Keep guest containment if executable modules remain.

These are deep modules: deleting their implementation would distribute the same
necessary complexity across callers or lose a concrete guarantee. By contrast,
deleting a frozen catalog from the product core need not complicate any live
caller. That is a more useful simplicity test than counting structs or crates.

**15. A practical order of work.**

1. Establish a small set of current behavioral acceptance exercises: first
   provider turn, read/search, approved edit and undo, denial/protected-path
   behavior, cancellation, and current command refusal/enforcement by platform.
   These establish the baseline; any chosen change to the execution contract
   needs its own policy acceptance cases.
2. Remove the duplicate live read definition and unsupported mode advertising.
   Move frozen commands and fake adapters into harness support. Reconcile the
   short current docs at the same time.
3. Extract task/planning/executor and unavailable runtime contracts as closed
   compatibility groups. Keep current security/effect tests; retain pinned
   outcomes through compatibility imports where possible.
4. Complete the memory-like context assessment in section 8 and review the
   execution trust-model alternatives in section 13. Resolve that product
   choice before planning backend removal; no sandbox deletion is agreed.
5. Decide the next useful product workflow. On that basis choose whether
   context tiering, executable Modules, and custom panels stay in the base
   product, become optional experiments, or are deferred.
6. Retire historical behavior with disclosed amendments, then remove code and
   update-only governance artifacts that no longer protect a current contract.
   Measure clean-build time, artifact size, first-turn latency, prompt/tool
   overhead, and actual coding-task outcomes before claiming those benefits.

This sequence separates behavior-preserving ownership work from deliberate
feature removal. The first step is not another framework, a broad new roadmap,
or a rewrite.

**16. Evidence ledger and limits.**

This audit applies the requested Truth-Loop ledger and the codebase-design
deletion test. Scope: ordinary architectural inquiry, one coherent pass plus up
to two factual repairs. Proposed extractions are recommendations, not verified
patches. The external Godot repository, live provider services, release builds,
and Linux/macOS sandbox enforcement were not exercised.

For this follow-up, the criterion is to assess both proposals without treating
them as accepted changes, and accurately distinguish harness authorization from
OS process confinement. The resulting judgment is strong support for reducing
the memory/context machinery and conditional support for sandbox removal only
under an explicit trusted-execution product contract.
Source inspection of the existing permission evaluator, approval ledger,
shell invocation, and sandbox seam supports that distinction. Formatting,
local links, and consistency of the revised recommendations are checked after
the edit. No whitelist enforcement or memory behavior has been implemented
or runtime-verified by this documentation change.

| Criterion                                                     | Check / evidence                                                                                                       | Expected versus observed                                                                                                                | Result                                       |
| ------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------- |
| Separate original direction from accepted lean direction      | `git show a10596a:AGENTS.md`; read ADR 0001/0036/0037                                                                  | Expected historical product intent; observed Godot-first origin and explicit later pivot                                                | pass                                         |
| Quantify scope without counting local/build artifacts         | `git ls-files` plus physical-byte/line census shown above                                                              | Expected tracked sources only; observed the counts in section 2                                                                         | pass                                         |
| Ground removal candidates in real consumers                   | `rg -n -e TaskRuntime -e PlanningFlowState -e compile_executor_brief crates harness`; inspected imports and call sites | Expected live callers if frameworks were in use; observed harness/tests/benchmarks for these entry points                               | pass for local source inspection             |
| Preserve current security and useful seams in recommendations | Inspected live tool session, mutation adapters, worker, provider registry, and sandbox selection                       | Expected concrete guarantees; observed real authorization, checkpoints, fixed credential routes, and responsive worker responsibilities | pass for analysis scope                      |
| Verify dependency architecture check                          | `npm run check:rust`                                                                                                   | Expected success; observed `Rust architecture check passed`, exit 0                                                                     | pass                                         |
| Verify reachability catalog, without mistaking it for proof   | `npm run check:reachability`                                                                                           | Expected honest heuristic catalog; observed 67 catalogued modules of 226, exit 0                                                        | pass for catalog consistency only            |
| Resolve full dependency metadata offline                      | `cargo metadata --offline --locked --format-version 1`                                                                 | Expected resolved graph; observed missing cached `reqwest` package                                                                      | unknown for Cargo-validated dependency graph |
| Prove safe extraction/deletion and performance savings        | No extraction or release comparison performed                                                                          | Source evidence cannot establish those outcomes                                                                                         | unknown; future implementation work          |

Additional gate observations:

- `npm run check:docs`: pass, exit 0; all local Markdown targets resolve,
  including this report's source links.
- `npm run check:docs-truth`: exit 0 with warnings about stale local Node
  workspace directories. It validates tracked path/script/status syntax,
  rather than semantic truth, and excludes this new untracked report.
- `npm run check`: failed at the initial formatting stage, exit 1, because
  116 files under the pre-existing untracked `.reasonix` directory do not
  match Prettier. Later stages were not reached. Those files were left
  untouched; this audit does not claim a green full gate.

The reachability check explicitly calls itself a ratchet, not a proof. Its table
over-lists live code reached through re-exports and internal module paths. In
particular, live mutation, generic-provider, and module-host implementation must
not be deleted merely because the table lists it. The call-path findings above
use source inspection rather than treating those 67 rows as a removal list.

A fresh source reviewer independently traced context composition, module
activation/contribution, provider routing, and the frozen/live vocabulary split.
Its challenge exposed the missing context capability and empty-summary search
gap; those findings are incorporated above. It also confirmed that module
activation executes guest code and that named-provider route restrictions are
substantive guarantees. Two factual repair passes were used; no implementation
repair was attempted.

Only this research report was added. Product source, existing canonical docs,
Cargo manifests/locks, and the user's `.reasonix` files remain unchanged.
The complete gate is not green in this working tree, and no current Rust
build/test, live sandbox, release-size, or task-quality result is claimed.

## Phase 1 extraction dispositions

Phase 1 of the [overhaul plan](2026-11-04-overhaul-phases.md#L208) executed the
first two extractions and classified every remaining candidate group by actual
callers rather than by reachability alone. Source commit for every row:
`07ee812`. The line counts below were measured for this table (Rust files only,
including tests, comments, and blank lines); they differ slightly from the audit
figures above because two groups have since moved.

| Group                                                                                                                                                                        | Disposition                                                                            | Live callers (product crates)                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   | Replay / bench / test callers                                                                                                                                        | What must be verified before any removal                                                                                                                                                                                                                                     |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Frozen command catalog — 51 entries (was in `siralos-core`)                                                                                                                  | **EXTRACTED** → `harness/src/replay_commands.rs` (Phase 1 C1)                          | None. No `crates/` importer; `siralos-cli` owns its own dispatch vocabulary.                                                                                                                                                                                                                                                                                                                                                                                                                                    | `command-catalog` and `cli-session` differential subjects (`harness_cli_session.rs`, `subjects/r13_authority.rs`).                                                   | Retire those two subjects and re-pin the corpus: the 51 entries, their order, wording, and revision algorithm are digest-bound records.                                                                                                                                      |
| Production-public test fakes — `FakeRepositoryBackend`, `FakeRepositoryFixtureEntry`, `FakeGodotDocsSource`, `FakeRepositorySource` plus their fixture types                 | **EXTRACTED** → `harness/src/harness/replay_fixtures.rs` (Phase 1 C2)                  | None. No product crate, unit test, or public doc imported them; the real resolver and normalization stay in adapters.                                                                                                                                                                                                                                                                                                                                                                                           | `reference-identity` and `research-policy` subjects (`subjects/r13_reference.rs`).                                                                                   | Retire those two subjects. Until then the fixtures are replay-owned; `MUTABLE_REF_REFUSAL_MESSAGE` remains in adapters and is reused, not duplicated.                                                                                                                        |
| Task/planning/executor cluster — 22 files, 13,531 lines (`task` 9/5,778, `planning` 5/3,178, `executor` 8/4,575)                                                             | **EXTRACTED** → harness/src/task, harness/src/planning, harness/src/executor (Phase 8) | None. Searching `crates/siralos-cli/src` and `crates/siralos-adapters/src` for `siralos_core::{task,planning,executor}` returns zero importers.                                                                                                                                                                                                                                                                                                                                                                 | Differential subjects over the task/planning/executor contracts, plus `harness/benches/task_baseline.rs`.                                                            | Every covering subject retired or re-homed; the external Godot module checked for use of these public interfaces; identity/revision bindings used by approval kept in core.                                                                                                  |
| Unavailable visual/interaction/QA/profiling workflows — `runtime/{visual,interaction,qa,profiling}.rs` (2,042 lines at audit; `runtime/` now 15 files / 6,150 lines)         | **RETIRED (v93)** — modules and subjects removed                                       | None. No `crates/` importer of `runtime::visual`, `runtime::interaction`, `runtime::qa`, or `runtime::profiling`.                                                                                                                                                                                                                                                                                                                                                                                               | `visual-evidence`, `run-interaction`, `qa-workflow`, `run-profile` subjects pin the typed `unavailable` outcomes.                                                    | Each subject retired deliberately (they are the evidence that these paths refuse), and the generic runtime boundary that still serves live gating kept.                                                                                                                      |
| Knowledge / reference / research / doctor / instructions — 5 files, 5,383 lines (`knowledge` 1,325, `reference` 1,348, `research` 1,181, `doctor` 1,161, `instructions` 368) | **SPLIT** — knowledge **RETIRED (v94)**; reference/research/doctor/instructions stay   | Yes, at two levels. Adapter-to-core edges: `siralos-adapters::reference` imports `siralos_core::reference`, and `siralos-adapters::research` imports `siralos_core::research`, so those core modules are live dependencies of shipped adapters and are not CLI-reachability findings. CLI reachability: `crates/siralos-cli` imports none of the four; `doctor` redaction is consumed inside core by `executor/brief.rs` and report rendering, and `instructions` has no importer outside core and the harness. | `instructions-resolution`, `reference-identity`, `research-policy`, `capability-doctor` subjects; `knowledge-revisions` retired with the knowledge module (two ids). | Separate each module's shared pure helper (identity, bounded text, redaction) from its contract before moving anything; a single sweep named `context` or `knowledge` is not safe, and the adapter-to-core edges above must be preserved rather than treated as unreachable. |
| Historical security profile table — `crates/siralos-core/src/security.rs` (369 lines)                                                                                        | **DEFER** — replay table, no second authority system                                   | `crates/siralos-core/src/research.rs` (`ResearchService`) imports `CapabilityPolicy`, `PermissionDecision`, `SandboxProfile`, and `evaluate_permission` for the `research.fetch` gate; live authority is also `tool::permission`, one-time approvals, and profile narrowing.                                                                                                                                                                                                                                    | `security-permissions` subject, `subjects/r13_authority.rs`, plus the `harness.rs` re-exports.                                                                       | The covering subject retired and the live permission model confirmed unchanged; the table's own documentation already says it owns no second authority.                                                                                                                      |

Extraction changes product ownership, not total maintenance: the two moved
groups reduce what the product crates carry, and the harness still carries them
until their subjects are retired. None of the `DEFER` rows is blocked on
contract design; each is blocked on a deliberate corpus/disposition decision,
which is why they stayed. No row was removed on reachability evidence alone:
each was checked for actual callers first, and the two executed moves had no
product consumer at all.
