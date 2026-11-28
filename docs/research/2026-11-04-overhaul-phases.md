# Siralos overhaul and refactor phases

Analysis date: 2026-11-04. Local implementation baseline: `07ee812`.
This is a proposed overhaul sequence, not a record of shipped work or a
replacement for the status ledger in [ROADMAP.md](../../ROADMAP.md#L492).
No implementation, permission change, dependency installation, or removal has
been performed for this plan.

The detailed supporting investigations are the
[harness simplification audit](2026-11-03-harness-simplification-audit.md) and
[reference fusion study](2026-11-03-reference-fusion-study.md). This document
turns their findings and the user's corrections into an implementation route.

## 1. Recommended destination

Siralos should open a folder into a small, useful coding harness. Users should
be able to inspect what it will send to the model, control which files it can
read or edit, and customize its functionality through explicitly selected
plugins. A declarative package/build/composition format should make those
plugins and the customized harness reproducible. Siralos should be able to
help write a plugin through the same development tools it uses for other code.

This preserves the accepted small privileged Host in
[ADR 0036](../adr/0036-lean-product-composition-and-extension-model.md#L34).
The change from the earliest Godot-first product to a domain-neutral harness
was deliberate; this proposal develops the later lean vision. Godot remains
an optional, externally maintained module.

The influences have specific jobs:

- **DeepSeek Harness:** selected, inspectable compositions of functionality.
  Its architecture makes even its agent loop replaceable through plugins.
  Siralos can adopt composition without making its authorization guarantees
  replaceable by an ordinary plugin.
  [Primary architecture reference](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/architecture.md).
- **Pi:** a comprehensible working coding loop and progressive guidance. Its
  Skill documentation advertises metadata first and loads full instructions
  when needed.
  [Primary Skill reference](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/skills.md).
- **Nix flakes:** named inputs and outputs, dependency locking, and a repeatable
  way to build and compose packages. This is central to the proposed plugin
  standard. It is substantially more than an optional development shell.
  [Primary flake and lock reference](https://nix.dev/manual/nix/2.35/command-ref/new-cli/nix3-flake.html).

The architecture below is our recommendation from those sources and local
evidence. It is not an upstream design guarantee. The GitHub branch links are
mutable; the earlier research records snapshot limitations.

```text
presentation: terminal / future visual explorer
                         |
                  one owned Host session
                         |
       provider loop + request projection + tool dispatch
                         |
       shared authorization + bounded effects + checkpoints
                         |
        standard tools + selected optional plugin exports

package source + build recipe + locked inputs
                         |
                controlled build and checks
                         |
               verified plugin artifacts
                         |
      desired harness composition + composition lock
```

Keep the current three product crates. Core owns pure semantics, adapters own
I/O and execution implementations, and CLI owns presentation and composition.
Improve depth at existing interfaces before adding more crates, managers,
general event systems, or a second model runtime.

## 2. Current implementation compared with that destination

| Area                       | What exists at the baseline                                                                                                  | Gap and recommended change                                                                                                                                                                                 |
| -------------------------- | ---------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Coding loop                | A working provider/tool loop with bounded streams, cancellation, projection, terminal sanitization, and interactive approval | Retain and simplify ownership. The product does not need another task engine around this loop.                                                                                                             |
| Session ownership          | Provider and immutable registry are leaked to static lifetime in production composition                                      | Make their lifetime belong to the session. This also matters when the evaluation runner creates multiple sessions. No measured memory-growth claim is made here.                                           |
| Basic tools                | Both `read` and `workspace.read` use the same backend; both describe structural/summary modes the backend cannot deliver     | Expose one ordinary read tool, retain bounded exact reads and revisions, and amend the advertised unsupported modes. Keep list/search capabilities.                                                        |
| Historical orchestration   | TaskRuntime, planning/executor contracts, and several runtime workflows primarily serve harness or test callers              | Extract closed replay-only groups from product crates, then deliberately retire obsolete obligations when coverage and compatibility permit.                                                               |
| Permissions                | Capability-wide Allow/Ask/Deny plus protected paths and exact-action approval                                                | Add operation- and path-scoped Host policy with inheritance, exceptions, visible effective decisions, and revocation.                                                                                      |
| Outside-folder access      | Workspace path types reject absolute, drive, and traversal paths; no scoped outside-access approval flow exists              | Add explicit external resource requests and user grants without widening the canonical workspace.                                                                                                          |
| Commands                   | Bash uses pinned SRT where enforcement is proven; Windows refuses execution                                                  | Evaluate or replace the backend against the required file policy. An executable-name whitelist cannot enforce arbitrary child-process filesystem access.                                                   |
| Plugin packaging           | Module manifest validates identity, digest, ABI, optional executable component, capabilities, and UI specs                   | Evolve that same ecosystem into a package/build format with source identity, toolchains, dependency closure, checks, exports, and output identities.                                                       |
| Plugin execution           | Component activation and binding are real; declarative UI contributions have consumers                                       | General model-callable plugin tools are missing. The registry is built before module application and the WIT exports a narrow domain query/effect contract. Prove one useful tool contribution end to end. |
| Composition                | Workspace module desired state and profile narrowing are implemented                                                         | Preserve one desired-state route and add explicit preview, resolution, build, lock, and apply operations. Opening a folder must not acquire dependencies implicitly.                                       |
| Lockfile                   | Advisory profile-policy/module identities; no production authoring caller                                                    | Add versioned build/composition semantics. The current lock does not reconstruct a plugin's toolchain or transitive build dependencies. A lock never grants permission.                                    |
| Context                    | Optional graph/store/working-set machinery, separate representation storage, and context tools                               | Replace the disconnected default path with bounded retrieval, progressive Skill loading, and inspectable request assembly. Retain useful provenance and controls.                                          |
| Memory                     | Bounded conversation history and context contracts; no demonstrated general learned persistent-memory product                | Treat source retrieval, conversation compaction, project guidance, and persistent memory as different things. Add only the first three needed by the coding loop.                                          |
| Visual control             | Existing terminal UI and declarative module panels                                                                           | Add a file permission explorer backed by confirmed Host state. Keep one session and policy implementation across presentations.                                                                            |
| Documentation and evidence | Extensive historical decisions and pinned differential evidence, with contradictions in current-facing docs                  | Shorten the active developer entry path, reconcile current docs with code, and preserve digest-bound historical provenance.                                                                                |

Source anchors for that comparison:

- [Actual application](../../crates/siralos-core/src/tool/session.rs#L848),
  [session ownership and registration order](../../crates/siralos-cli/src/interactive/session.rs#L1140),
  [evaluation runner](../../crates/siralos-cli/src/evaluation.rs#L247).
- [Duplicate read tool](../../crates/siralos-adapters/src/tool/workspace_tools.rs#L211),
  [unsupported modes](../../crates/siralos-adapters/src/workspace/read.rs#L306).
- [Capability policy](../../crates/siralos-core/src/tool/permission.rs#L50),
  [live Host rules](../../crates/siralos-cli/src/interactive/config.rs#L485),
  [approval interface](../../crates/siralos-core/src/tool/registry.rs#L39),
  [workspace path semantics](../../crates/siralos-core/src/workspace/path.rs).
- The SRT execution implementation and its platform limits
  (a module under `crates/siralos-adapters/src/process/`, **deleted 2026-11-28** by
  ADR 0043 slice (c), so that module path no longer resolves),
  [shell command dispatch](../../crates/siralos-adapters/src/tool/bash_tool.rs#L287).
- [Module manifest](../../crates/siralos-adapters/src/module/manifest.rs#L59),
  [current WIT exports](../../crates/siralos-adapters/wit/module-abi.wit#L18),
  [live activation](../../crates/siralos-cli/src/interactive/modules.rs#L282).
- [Lock fields](../../crates/siralos-core/src/composition/lock.rs#L80),
  [production verification semantics](../../crates/siralos-cli/src/interactive/profile.rs#L65),
  [lock writer status](../../crates/siralos-adapters/src/lockfile.rs#L1).
- Empty-edge startup graph and immutable tool snapshots/metrics assembly
  (retired with the archived context family),
  [Skill body projection](../../crates/siralos-cli/src/interactive/display.rs#L454).

There are two important qualifications to the context finding. The ordinary
Host rules omit `context.read`, and a narrowing profile cannot grant it; the
optional context tools therefore remain hidden under that policy. Also,
working-set assembly in `drive_tick` feeds metrics, while the normal provider
projection does not consume that assembled working set. Enabling a flag does
not establish an integrated memory system. These are source-wiring findings,
not comparative task-quality or performance measurements.

## 3. What to keep, extract, replace, and reconsider

**Keep and deepen:** the application/tool loop, provider adapters, bounded
stream handling, projection, the single interactive input owner, responsive
worker seam, exact reads and revision checks, protected configuration paths,
atomic mutation, checkpoints and user undo, sanitized output, and exact-action
approval. These earn their cost through live behavior and enforceable
properties.

**Extract before deleting:** replay-only command vocabulary, production-located
fake sources, disconnected task/planning/executor contracts, and unavailable
visual/interaction/QA/profiling workflows. The audit identifies four candidate
groups spanning 35 Rust files and 24,051 physical lines, including tests,
comments, and blanks. This is a scope for classification, not a promised deletion
count. Relocation reduces product ownership; total maintenance falls only when
obsolete behavior is retired. Shared primitives and external public consumers
must be checked before moving each group.

**Replace with a smaller integrated path:** duplicate read exposure,
unsupported read advertising, leaked session ownership, eager full Skill
projection, disconnected context scheduling, and the limited advisory lock as
the answer to build reproducibility. Preserve compatibility through explicit
format versions or corpus amendments rather than silent reinterpretation.

**Reconsider after a real plugin works:** the exact WIT shape, Wasmtime packaging
and default distribution weight, and how much UI extensibility earns a place
in the standard bundle. The clarified plugin goal changes the earlier removal
argument: the executable module runtime may be valuable. Current narrow
integration does not justify deleting it before testing its intended use.

**Retire only after replacement evidence:** an execution backend, graph/context
features with retained users, or historical differential subjects. In
particular, sandbox removal was a proposal for review. It is not an agreed
instruction to enable unrestricted shell execution.

## 4. Phase 0 — Establish the contract and an executable baseline

**Purpose:** prevent a broad refactor from preserving the wrong product or
claiming capabilities that are still unavailable.

Agree one short target contract covering:

1. The standard bundle: one working loop, ordinary read/search/edit/write,
   provider routing, approval/checkpoints, bounded context, and existing
   presentation. Optional intelligence belongs in selected packages.
2. The first useful plugin export. Start with one bounded read-only analysis
   tool, implemented as a genuine executable plugin and callable by the model.
   A source-outline tool is a candidate; select an actual user need rather
   than making another synthetic-only conformance package.
3. The first supported build target and controlled build environment, and the
   runtime containment strategy. Extending the current component runtime is
   the starting candidate; accepting arbitrary ambient native code is not a
   consequence of having a manifest.
4. Read/Edit inheritance, hard denials, per-action confirmation, outside-folder
   grants, and what commands can truthfully enforce on each platform.
5. The first visual delivery. Extending the existing TUI is the smallest
   implementation path. A local graphical explorer is a presentation decision;
   it should use the same Host and can follow if it better serves the product.

Windows is a material delivery constraint, not final UI polish: the current
backend refuses commands there. If Windows is the first supported product
target, settle its controlled execution/build strategy in this phase. Direct
Host-owned file controls can ship earlier, but the complete local plugin
author/build workflow cannot be called available until that strategy is proven.

Update the relevant accepted architecture decisions only when their new
behavioral choices are made. Keep this phase to decisions needed by the first
working increment; do not design every possible extension category.

Establish a fresh executable baseline with repository dependencies available.
Record a small, fixed coding workload and measurements of startup, request
size, Skill bytes, repeated-session resource use, and task outcomes. Physical
line counts and a debug executable's size are not performance evidence.

Resolve the repository gate's treatment of local `.reasonix` metadata through
an explicit repository decision. Do not format or delete user-owned local data
just to make the check pass. The local decision and fresh measurements are in
the [Phase 0 contract and baseline](2026-11-11-phase-0-contract.md).

**Exit:** one target contract, one selected plugin/use case and supported build
target, an honest platform capability matrix, and recorded baseline checks.
Release identity/license blockers already recorded in ROADMAP remain separate.

## 5. Phase 1 — Shrink and repair the current working Host

**Purpose:** make the real product path smaller before expanding extension
behavior. Preserve the functioning coding loop.

Work in small groups:

- Make provider and registry ownership belong to a session; remove the
  production `Box::leak` pattern without adding a second runtime or global
  lifecycle manager. Exercise repeated creation, cancellation, and teardown,
  including evaluation sessions.
- Choose one model-facing read name, retain its backend and revision semantics,
  and remove unsupported structural/summary claims. Historical names can remain
  inside replay compatibility. Amend affected model schemas and differential
  expectations deliberately.
- Move the frozen command catalog and fake infrastructure into harness ownership
  first. Then classify the four unavailable runtime workflows and the broader
  task/planning/executor cluster by actual callers and shared dependencies.
- Remove unused wrappers only when the complexity disappears with them. Keep
  the UI worker: it prevents provider I/O from freezing input/rendering.
- Reconcile README, ARCHITECTURE, SECURITY, PROJECT_CONTEXT, and ROADMAP's
  contradictory mutation/tool status. Make new-session guidance point to a
  concise account of the live path and the canonical status ledger.

Core must not depend on the excluded harness to retain a historical type.
Where a real product consumer needs a primitive, retain a small pure primitive
and move only the replay contract around it. Check the external Godot consumer
before withdrawing public module interfaces; that repository was not inspected
in this audit.

**Remove/extract:** compatibility vocabulary, test fakes in product source,
closed simulation workflows, and redundant projections. Do not convert
extraction into a rewrite of the differential tooling merely to remove Node.

**Exit:** a real coding session retains current behavior; repeated sessions
release owned resources; one read definition tells the truth; each candidate
legacy group has a retained/extracted/deferred disposition backed by caller
evidence. Pinned outcomes remain unchanged for pure extraction. Remaining
larger extractions may continue alongside later phases rather than blocking
the first useful plugin indefinitely.

## 6. Phase 2 — Introduce one path-scoped permission implementation

**Purpose:** make the proposed explorer control actual access across all live
routes, including context and plugin effects.

Extend the existing policy/effect seam rather than adding separate permission
engines for each UI or tool. Pure decision semantics belong in core;
identity-bound I/O and trusted user grant storage belong in adapters. The
session owns the active policy revision and pending user requests.

Deliver this in two readiness increments: **2a**, shared policy decisions and
Host-owned file operations, and **2b**, enforced command/build execution for
the selected target. Context and explorer work can use 2a while 2b continues.
Executable plugin builds require 2b on their claimed target. These are delivery
cuts within this phase, not additional permission implementations.

Recommended initial semantics:

| User control            | Host meaning                                                                                                                                    |
| ----------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------- |
| Read allowed            | Bounded reading, listing, and search within the effective scope; request assembly and derived context obey the same scope                       |
| Edit allowed            | Create/modify under an allowed directory, or modify the allowed file, subject to existing mutation and approval gates; the UI requires Read too |
| Folder setting          | Inherited by descendants unless a more specific explicit rule applies; new files inherit from their parent                                      |
| Explicit X / deny       | Hard denial for that scope; the model cannot turn every denial into another approval request                                                    |
| Protected configuration | A Host-enforced ceiling; ordinary file permission toggles cannot permit model changes to behavioral/security configuration                      |
| Outside-folder request  | A separate resource request requiring explicit user approval for the displayed target, operation, and once/session lifetime                     |

File deletion remains unavailable. Rename/move and broader metadata operations
need their own semantics if later requested. An Edit checkbox must not silently
introduce these capabilities.

Scope permission and action confirmation are separate decisions. Today,
mutation/exec tools can require approval even under Allow. Preserve exact-action
confirmation initially, and decide explicitly if a future trusted user setting
can reduce those prompts. Bind one-shot approval to the intended operation,
input and resource identity, plus the relevant task/policy revision; stale or
changed requests must not reuse it.

Outside access must not turn an external directory into another implicit
workspace. Keep the original canonical root, issue a scoped resource handle,
and use it only in approved operations. An external file must still pass
identity, revision, bounded-read, checkpoint and effect checks appropriate to
the operation. Grants live in trusted Host state, are visible and revocable,
and cannot be granted by a project manifest, Skill, plugin, or model output.

The trusted user-facing popup may show the actual target path. Providers and
report-safe output must instead use workspace-relative names or opaque external
resource aliases. Approval does not waive the existing rule against exposing
absolute workspace, cache, mirror, executable or credential paths to providers.
An alias grants no authority by itself; the Host resolves it against the active
resource identity, operation and grant lifetime. See the
[standing path non-disclosure rule](../../AGENTS.md#L67).

Cover reads through list/search, context scanning and caches, exact reads,
write/edit, module Host imports, and command/build execution. A denied file's
contents must not leak through a summary, search match, stale cache, error, or
provider projection. Distinguish filename visibility from content Read if the
product intends to show denied names to the model; the user explorer itself
can render Host state that the model is not permitted to receive.

Revocation needs an explicit cutover. Immediately stop admitting operations
using the grant, advance the policy revision, and invalidate pending approvals.
Fence in-flight Host effects/results against that revision; cancel and reap
affected command/build processes and close granted handles before confirming
revocation as effective. Static filesystem grants issued at process launch do
not disappear because the policy table changed. If termination cannot be
proven, stop the affected run and report revocation as incomplete.
The former launch-time settings and cancellation loop
(`crates/siralos-adapters/src/process/`, whose enforcing run loop was **deleted 2026-11-28** by ADR 0043
slice (c)) illustrated why changing Host policy alone does not revoke a running child. No
subprocess now receives an OS policy at launch, so the observation survives as a design lesson,
not as a current mechanism.

Filter raw historical tool results as well as summaries, caches and other
derived context from subsequent projections. If source lineage is incomplete,
start a fresh conversation projection without the affected transcript, preserving
pairing for anything retained. Revocation cannot recall bytes already sent to a
provider or reverse effects committed before the cutover; report these limits
plainly. A failed or cancelled old request must not reintroduce revoked content.

**Execution decision inside this phase:** harness policy can enforce Host-owned
I/O and contained guest effects. It cannot inspect and stop arbitrary file
syscalls inside an ordinary shell process by checking the tool name. Choose a
minimal enforcement adapter that can express the scopes, or keep that execution
route unavailable. Retain the current pinned backend until a replacement proves
the required properties. Its current canary does not establish every future
per-file inheritance or deny-exception rule.

Known toolchain/system read roots must be inspectable execution inputs,
separate from project grants. Blocked child-process I/O is not automatically a
resumable popup: request anticipated scopes before launch, and return a clear
failure when undeclared access is denied. A reliable pause/approve/retry flow
for arbitrary syscalls would require an additional proven mechanism.

An execution grant also does not supply per-file atomic writes, automatic
checkpoints or undo for a child's own mutations. Those current guarantees apply
to Host `write`/`edit`. Controlled builds should read declared sources and write
only approved staging/output scopes; any wider mutation guarantee needs its own
implementation and evidence.

**Exit:** exercise inheritance, exclusions, newly created files, stale grants,
revocation, traversal, symlink/junction/case substitutions, and outside approval
through the actual effect routes for 2a. For 2b, prove command/build restrictions,
child confinement, network policy, timeout/cancel, and relevant races on each
claimed platform. Include revocation while a child waits before a second read,
in-flight Host effects and old provider results, and raw-history removal after
revocation. Windows execution remains unavailable until its own proof passes.
Skipped probes are unknown. A pathname recheck alone is not enforcement.

## 7. Phase 3 — Prove the plugin package/build format end to end

**Purpose:** deliver the central flake-inspired capability through one useful
plugin, before designing an extensive framework.

Evolve the existing Module manifest and lifecycle. User-facing "plugin" and
the code's "Module" refer to the same ecosystem. Avoid a second parallel
package manager or another identity-renaming campaign.

The first version needs a compact declarative contract for:

| Part                | Minimum useful information                                                                                                              |
| ------------------- | --------------------------------------------------------------------------------------------------------------------------------------- |
| Package             | Stable identity, format version, Host/interface compatibility                                                                           |
| Inputs              | Source content identity and the dependencies needed to build                                                                            |
| Build               | Pinned toolchain, target platform, recipe, controlled environment and permitted inputs                                                  |
| Checks              | Declared tests/conformance checks with bounded execution                                                                                |
| Exports             | The one supported tool contribution shape, with stable names, schemas and bounded typed results; existing supported UI specs can remain |
| Requested authority | Declared Host capabilities and file/process/network needs, shown for review                                                             |
| Outputs             | Named runtime artifacts and content digests, with build/check evidence                                                                  |

Resolve and lock the transitive build inputs. Reuse Cargo and other established
dependency resolvers for supported languages, recording or binding their
lockfiles and source digests. Toolchain identity, build scripts, source trees,
environment, target libraries, and relevant platform inputs all matter. Merely
recording a plugin version and artifact hash is artifact verification, not a
reproducible source build.

Build dependencies are not the same as runtime plugin-to-plugin dependencies.
Libraries can be packaged into a plugin's controlled build without introducing
a runtime graph of plugins calling one another. Begin with independent plugins
and Host exports; add runtime dependency resolution only for a demonstrated
use case. This respects ADR 0036's initial extension scope while fulfilling the
user's dependency-management requirement.

The runtime increment must close the present integration gap: discover and
validate exports, construct the model-visible registry from the selected
composition, invoke the actual guest implementation, mediate its effects, and
return a real result in a provider/tool round. Lifecycle activation by itself
does not satisfy this criterion. Version the WIT change and preserve or
explicitly migrate old packages; the current frozen domain identifier cannot
be repurposed silently.

Use a single supported build implementation first. Actual Nix is one possible
implementation, not a requirement inferred from the user's inspiration.
Whichever implementation is selected must demonstrate the stated input control.
Do not claim hermeticity for a recipe that invokes ambient tools or fetches
unlocked data during a build.

Build scripts are executable code. Resolution/download, staging directories,
builds and checks require explicit controlled effect routes. Existing private
run-directory creation, caches, reference materialization, and node/npm script
execution are unavailable by reviewed parity decisions. A new "plugin build"
name must not bypass them; introduce the needed enforceable primitives and
deliberate corpus amendments first. Keep runtime grants separate from build
input access and any explicitly approved dependency download.

**Remove/replace:** the assumption that package digest plus ABI equals a build
standard; the registry ordering that prevents general plugin tool exports;
synthetic conformance as the only evidence of extensibility. Keep conformance
fixtures as tests alongside the useful plugin.

**Exit:** the useful example or a companion build fixture must exercise a real
transitive dependency chain. Build in isolated controlled environments on the
same declared target from locked inputs, compare output digests, run checks,
and invoke the useful plugin through the real coding loop. A second directory
sharing ambient tools, dependency caches and environment is insufficient.

Vary build-root paths and irrelevant host environment/cache state; deny network
fetches during the locked build and reject undeclared dependency/tool/input
access. Account for time, randomness and other nondeterministic inputs according
to the chosen build mechanism. Demonstrate refusal of incompatible/tampered
artifacts. Changing source, toolchain or transitive dependencies must produce
an explained lock change or failure. Matching outputs establish repeatability
for the exercised recipe/target, alongside the input-control evidence; they do
not prove universal hermeticity. If digests differ, the reproducibility criterion
fails until diagnosed and repaired; do not weaken it to "both compiled."

## 8. Phase 4 — Reproduce a customized harness from declarative composition

**Purpose:** turn successful plugin packages into the user's selectable harness.

Extend `siralos.toml` and version `siralos.lock` rather than inventing a second
configuration stack. Separate three roles:

1. **Desired composition:** selected plugin sources/versions, supported export
   selection, declarative settings, and a standard base bundle.
2. **Resolved lock:** exact package/build inputs and output identities, the
   exact Host/standard-base release or build identity, selected provider adapter
   and Skill/guidance content identities, context-policy identity and relevant
   resolved composition settings. Host/ABI compatibility is checked separately;
   compatibility alone does not pin the implementation being reconstructed.
3. **Local authority and secrets:** actual user grants, credentials and
   machine-specific bindings. These remain trusted local Host state and are
   never conferred by a portable lock.

Bind declared stable guidance to its content identity and distinguish it from
working project files intentionally read live. Record model/provider routing
and only the strongest model identity actually available; undisclosed remote
provider internals and changing project content are outside the artifact
reproducibility claim. A pinned Host identity may require a matching installed
release; it does not authorize automatic replacement of the running binary.
This extends the existing
[portable identity/lock semantics](../adr/0036-lean-product-composition-and-extension-model.md#L251)
through an explicit format migration.

Provide explicit operations to inspect the effective composition, resolve or
update inputs, build/check packages, review the change, and apply the result.
Command spellings should follow the existing vocabulary when implemented;
this plan does not add placeholder commands. Startup verifies an already
resolved local composition and diagnoses missing/drifting inputs without
automatic network acquisition.

The present authority-only advisory lock cannot silently become the new build
lock. Define a format migration with clear old-lock diagnostics and explicit
user-triggered creation/update. The new lock may be authoritative for selected
build identities while still conveying zero permission.

Apply validated composition changes as a coherent session transition. Reject
conflicting export names and incompatible packages. A failed build, validation,
or activation must preserve the previous usable composition; changes to
model-visible tools occur at a well-defined idle/restart point rather than
mid-tool-call. Config reload must not become another runtime or a general hot
reload framework.

**Exit:** reconstruct a nontrivial customized composition in two clean working
locations on the supported target. Verify the same Host/base, plugin, adapter,
selected stable-guidance and policy/configuration identities as well as tool
definitions. Changed Host/base or selected Skill bytes must cause explicit lock
drift or refusal. Report missing credentials separately and require fresh local
permission decisions. An update has an inspectable input/export/authority request
diff and a failed update preserves the prior setup. Reproducible
packages/configuration do not imply identical LLM answers or byte-identical
artifacts across different platforms.

## 9. Phase 5 — Replace the memory-like context path with a useful minimum

**Purpose:** make context smaller, explainable, and visibly connected to actual
requests. This track can proceed after the shared permission interface in
Phase 2a; it need not wait for execution-backend or plugin packaging completion.

Keep four concepts distinct:

- **Guidance:** project instructions and selected Skill metadata, with full
  Skill bodies loaded on explicit need and within the permitted source scope.
- **Source context:** bounded list/search/exact reads, with source identity,
  revision/provenance, and request-size accounting.
- **Conversation:** recent messages and correctly paired tool calls/results;
  explicit bounded compaction when necessary.
- **Persistent learned memory:** a separate product decision with retention,
  correction and deletion semantics. Do not introduce it implicitly here.

First implement a simple retrieval baseline through existing tools and the
actual request projector. Add an inspector showing which guidance, sources,
history, and summaries are being sent and why, without exposing secrets or
absolute Host filesystem paths to the provider. Use relative resource names or
opaque aliases even when the underlying access was approved. Selected Skill metadata should not
eagerly embed every selected body's full instructions.

For compaction, retain recent complete turns and tool-result pairing. A summary
is derived, untrusted context with source references and known omissions; it
cannot become project instructions, permission, or completion evidence. Failed
or cancelled compaction leaves the prior usable history intact. Source changes
and permission revocation invalidate affected retrieval/summary artifacts.

Then compare that baseline with the optional graph/working-set subsystem using
fixed representative coding tasks and actual projected requests. Remove graph
edges/tiers/priority scheduling and representation layers that lack a retained
consumer or measurable benefit. Extract any remaining replay obligations first.
Keep shared provenance, content identity, truncation helpers and useful context
controls when live consumers need them. Do not delete every module named
`context` as a single sweep.

**Exit:** inspection of real provider requests proves metadata-first Skill
loading, bounded source retrieval, paired-history retention and effective
permission filtering. Exercise stale source, denial, revocation, oversized
input, and failed/cancelled compaction. Record task results and request sizes
against the baseline before claiming a quality or efficiency improvement.
The graph path is either removed or justified by observed product use.

## 10. Phase 6 — Deliver the visual permission explorer

**Purpose:** implement the user's folder-first interaction over confirmed Host
state. UI development can start against Phase 2a's interface while execution,
plugin and context tracks continue.

The first useful view should show the opened folder, a file tree with Read and
Edit controls, and the currently effective inherited rules. Use mixed states
for partial folders and distinguish explicit settings, inheritance, and locked
Host denials. Explain creation under a directory through its Edit setting.
Show the active workspace root and scoped outside grants without implying
external folders have become part of the original workspace.

For a direct Host request outside the folder, pause that operation and show a
modal/popup with the exact target, requester, read/edit/execute need, lifetime,
and effects being approved. Denial/cancellation performs no effect. Approval
returns to the same pending request only if its identity and revisions still
match. Add a visible list of active grants and revoke controls.

Display plugin authority requests and build/composition changes using the same
policy vocabulary. Couple the explorer with a focused diff/approval view and
request-context inspector, reusing existing surfaces where practical. Keep
unsupported execution controls disabled with a truthful reason.

The UI requests a policy change; the Host validates it and returns effective
state before the UI presents it as active. Headless operation must refuse an
Ask when no approval channel exists. A local graphical frontend, if chosen,
should call the same session/effect interface; it does not get its own grants,
provider loop, or private file-access implementation.

**Exit:** a user can open a folder, inspect and change inherited Read/Edit
rules, observe an actual allowed and denied tool request, approve a scoped
outside access, and revoke it. Exercise stale popup responses, repeated prompts,
protected configuration, policy changes during activity, and noninteractive
refusal. UI state must match effective Host decisions. Integrate the plugin
composition and context inspectors once their tracks land.

## 11. Phase 7 — Let Siralos help author plugins

**Purpose:** make customization a normal coding workflow against the proven
package format. This follows Phases 3 and 4.

Provide a small authoring example, interface documentation, and a Skill for
the selected build implementation. The user asks for a feature; Siralos creates
or edits a plugin project within approved scope, resolves dependencies through
the controlled route, runs its build and checks, and presents its exports,
input changes and requested authority. The user activates it through the
ordinary composition path after review.

Generation, successful tests, and an artifact digest confer no activation or
permission. Editing ordinary source is separate from changing protected
workspace composition; use the existing trusted authoring operation for the
latter. A broken generated plugin must leave the active harness intact.

**Avoid adding:** a separate creator agent framework, TaskGraph, general Hooks,
an autonomous marketplace, automatic acquisition, or `/evolve` execution.
Normal development plus a package standard should satisfy this use case first.

**Exit:** start from a user-requested useful feature, produce a new package with
a real dependency, reproduce its build, run checks, inspect the authority
request, explicitly activate it, and use it in a later coding task. Also prove
failed builds and excessive authority requests leave the existing setup usable.

## 12. Phase 8 — Retire obsolete obligations and verify the product

**Purpose:** ensure the overhaul actually reduces retained complexity and
delivers the promised experience.

Migrate active regression coverage onto the real session, authorization,
plugin/build/composition, context and UI paths. Preserve the frozen TypeScript
oracle unchanged. Pure extraction keeps current results; intentional behavior
changes use disclosed candidate-authored expectations, version changes, and
reviewed supersession/retirement records. Retire replay-only implementation
only after its continuing contract has an explicit disposition. A disappearing
test is not evidence that behavior still works.

Remove extracted legacy code when its obligations and external consumers no
longer require it. Archive old discovery guidance outside the default bootstrap
path while retaining historical links and digest-bound evidence. Remove the
old command sandbox backend only if its replacement proves every promised
execution property; otherwise retain the minimal enforcing adapter. Remove
superseded context machinery after its simpler replacement has live evidence.

Measure the same startup/request/resource/task workloads from Phase 0. Report
product dependency closure, public interface, active documentation and total
retained-code changes separately. Do not equate moving 24,051 lines into a
harness with deleting them, or report a smaller debug binary as a product
performance result.

Run the required local gates and platform-specific enforcement/reproducibility
checks. Refresh canonical current-facing docs and ROADMAP only with observed
results and remaining limitations. Publishing still depends on the existing
owner-controlled identity, licensing and external-repository decisions.

**Exit:** the standard harness works, a custom harness reconstructs, a useful
plugin can be authored and used, the permission explorer controls real access,
context is inspectable and bounded, and each advertised platform has direct
evidence for its claims. Remaining unavailable capabilities are named plainly.

## 13. Dependencies, delivery slices, and the first work to take

```mermaid
flowchart TD
    P0[0 Contract and baseline] --> P1[1 Lean working Host]
    P1 --> P2A[2a Shared policy and Host file effects]
    P2A --> P2B[2b Execution proof for build target]
    P2B --> P3[3 Useful plugin package and build]
    P3 --> P4[4 Reproducible harness composition]
    P2A --> P5[5 Simple integrated context]
    P2A --> P6[6 Permission explorer]
    P4 --> P7[7 Assisted plugin authoring]
    P4 --> P6I[Explorer integration]
    P5 --> P6I
    P6 --> P6I
    P6I --> P8[8 Retirement and product verification]
    P7 --> P8
```

These are dependency phases, not a demand for nine long serial projects.
Package schema and the useful example can be designed during Phase 0/1;
controlled builds need Phase 2b on the selected target, while context/explorer
delivery needs 2a. Research into execution backends can start in Phase 0.
Most important,
legacy extraction must not become an indefinite prerequisite to the plugin
proof or the explorer.

Recommended reviewable delivery slices:

1. **A leaner existing harness:** owned session, honest tool schema, first
   closed replay extraction, accurate current documentation.
2. **Visible control:** path policy plus the first explorer, with outside-file
   approval for Host-owned tools and truthful command/platform availability.
3. **Reproducible customization:** one real plugin, controlled build, versioned
   manifest/lock, and reconstruction of a selected custom composition.
4. **Integrated everyday use:** progressive context, assisted plugin creation,
   inspector integration and justified legacy retirement.

Start with the short Phase 0 contract and the session/read cleanup, while
specifying the first useful plugin against the existing runtime. Do not start
by replacing all three crates, deleting SRT, or implementing a general-purpose
package ecosystem. After this plan, actual authority/ABI/build changes require
their normal focused design and evidence gates; this report authorizes none of
them by itself.

## 14. Verification ledger and limits of this analysis

Truth-loop scope: ordinary inquiry, one coherent evidence pass with up to two
factual repairs. Source inspection establishes the comparison. Implementation
security, runtime behavior after the proposed changes, reproducible artifacts,
and performance gains remain unknown until the phase exit checks run.

| Criterion                                                         | Check/evidence                                                                                                                                              | Expected versus observed                                                                                                     | Status                                                  |
| ----------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------- |
| Compare with the current product path                             | `git rev-parse HEAD`; targeted `Get-Content`/`rg -n` on the linked source files; supporting audit                                                           | Baseline `07ee812`; live session, policy, module, lock and context wiring located                                            | pass at source-inspection level                         |
| Preserve the clarified package/build/composition requirement      | Re-read the user's corrections against Phases 3, 4 and 7                                                                                                    | Transitive build inputs, reproducible build proof, custom composition and assisted authoring are central deliverables        | pass as plan coverage                                   |
| Preserve the permission explorer and outside approval requirement | Compare Phases 2 and 6 with the stated folder/checkbox/popup flow                                                                                           | Shared Host policy, inheritance, explicit scoped approval, revocation and UI confirmation are specified                      | pass as plan coverage                                   |
| Avoid an unproven sandbox removal                                 | Inspect current backend and proposed Phase 2/8 exits                                                                                                        | No ambient fallback; replacement requires equivalent proven properties for the advertised scopes and platform                | pass as recommendation; replacement feasibility unknown |
| Provide phases that can be completed and reviewed                 | Inspect each purpose, removal scope, exit and dependency                                                                                                    | Working Host, permission, package, composition, context, UI, authoring and retirement increments each have observable exits  | pass as plan structure                                  |
| Validate document formatting and local targets                    | `npx --no-install prettier --check docs/research/2026-11-04-overhaul-phases.md`; `npm run check:docs`; `python -` local-link checker in the task transcript | Targeted formatting and docs checks passed; 119 local targets and 109 source-line references passed across the three reports | pass for documentation integrity                        |
| Establish a fresh full executable gate                            | `npm run check`; `cargo metadata --offline --locked --format-version 1`                                                                                     | Existing formatting obstruction and missing offline dependency prevent a fresh full executable proof                         | unknown for executable behavior                         |

Challenge lenses used: correctness against every user clarification, regression
against the working loop and external module contract, authority across Host
and child execution, and scope against introducing another speculative
framework. At the initial planning handoff, fresh research agents were
unavailable due usage limits, so that version had source inspection and
self-review. The subsequent final soundness review below adds an independent
review of the plan; neither review proves the proposed implementation.

Initial planning validation: targeted Prettier and `npm run check:docs` passed, as did
`npm run check:rust` (the architecture check, not Rust compilation/tests).
The direct link checker passed 119 local targets and 109 source-line references
across all three reports. Documentation checks that enumerate tracked files
do not by themselves validate this untracked report, which is why its targets
and formatting were checked directly too.

`npm run check` exited 1 at its first formatting stage: 116 pre-existing files
under untracked `.reasonix` do not match Prettier. Those files were untouched;
later full-gate stages did not run. `cargo metadata --offline --locked
--format-version 1` exited 1 because `reqwest` is not present in the offline
index/cache. No fresh compile, test, runtime enforcement or build-reproducibility
result is inferred from these documentation/source checks. Tracked product
files are unchanged.

## 15. Final soundness review

**Tenet: converged at loop 2. Best timeline: 0 → 1 → 2.**

The user requested a final check of the preceding analysis and plan. The review
uses truth-loop's criterion/evidence ledger and tenet's traceability, earned
scope, consistency, exactness and testability checks. Scope is inquiry and
documentation correction, with one coherent review and up to two repairs.

Loop 0 is the plan at the preceding handoff, retained verbatim in the task's
review snapshot. A fresh reviewer read the plan and primary sources without
the author's reasoning. It independently confirmed the principal live-wiring
claims and recomputed the legacy groups as 35 files / 24,051 physical lines.

Loop 1 found four material gaps, all accepted against source or the plan's
own promised exits: revocation of already-running operations, exact base and
guidance identities, transitive/ambient build-input exercises, and an
overly serial dependency diagram. The author also found provider-path privacy
wording inconsistent with the standing non-disclosure rule. The correction
pass updates the relevant requirements in place and clarifies that the earlier
audit's trusted unsandboxed option does not meet the later file-control promise.

| Criterion                                                            | Direct evidence / check                                                                                                         | Initial result and correction                                                                                                                                               | Current disposition                                           |
| -------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------- |
| Live wiring claims and candidate counts are accurate                 | `git rev-parse HEAD`; targeted `Get-Content`/`rg -n` on linked sources; `python -` tracked-file census in the review transcript | Independent checks confirm the named source paths and 22 + 4 + 8 + 1 files / 24,051 physical lines                                                                          | pass at source level                                          |
| Permission changes cover in-flight access and retained data          | Independent inspection of launch-time settings in the (since deleted 2026-11-28) enforcing-backend run loop and Phase 2         | Initially incomplete; now requires dispatch stop, policy revision, effect/result fencing, child cancellation/reaping, and raw-history filtering before effective revocation | pass at requirements level; independently rechecked in loop 2 |
| Reconstructed composition identifies the implementation and guidance | Independent comparison with ADR 0036 and Phase 4                                                                                | Initially omitted exact base/guidance identities; now binds Host/base, adapters, stable guidance, context policy and relevant resolved configuration                        | pass at requirements level; independently rechecked in loop 2 |
| Build proof exercises transitive and hidden inputs                   | Phase 3 exit compared with the package/dependency requirement                                                                   | Initially allowed empty dependencies and shared ambient inputs; now requires a real transitive chain and isolated/perturbed input-control exercises                         | pass at requirements level; independently rechecked in loop 2 |
| Dependencies allow useful parallel delivery                          | Compare Phase 2/5/6 prose with the Mermaid graph                                                                                | Initially inconsistent; now separates 2a Host-policy readiness from 2b target execution proof                                                                               | pass at requirements level; independently rechecked in loop 2 |
| Approved file access preserves provider path privacy                 | `rg -n 'Never expose absolute' AGENTS.md`; Phase 2 and Phase 5                                                                  | Removed the implied exception for approved absolute paths; providers use relative names/opaque resource aliases                                                             | pass at requirements level; independently rechecked in loop 2 |
| Main reference claims remain accurate                                | Fresh inspection of DeepSeek architecture, Pi Skill docs and the official Nix flake manual cited above                          | Principal composition/progressive-loading/locked-input comparisons remain supported; mutable upstream snapshot limits remain                                                | pass for sampled primary sources                              |
| Documentation corrections are internally valid                       | Targeted Prettier, direct local-link/line-bound checker, `npm run check:docs`                                                   | Prettier and docs checks exited 0; 123 local targets and 112 source-line references passed                                                                                  | pass                                                          |
| Proposed behavior is secure, reproducible or faster at runtime       | No implementation or runtime proof performed in this review                                                                     | A plan and source review cannot establish those outcomes; phase exits remain required                                                                                       | unknown; not claimed                                          |

Loop 2 independently re-read the revised requirements and found no remaining
material soundness gap. All four original findings and the privacy wording are
closed at the requirements level. It also confirmed the supporting audit now
distinguishes trusted unsandboxed execution from the requested file-control
promise. Runtime enforcement, build reproducibility, performance gains and
external Godot compatibility remain unverified.

| Loop | From | Gaps                                                                                                                       | Move    | Change                                         |
| ---- | ---- | -------------------------------------------------------------------------------------------------------------------------- | ------- | ---------------------------------------------- |
| 1    | 0    | In-flight revocation; base/guidance identity; build-input evidence; dependency ordering; author-found path-privacy wording | forward | Corrected requirements and audit clarification |
| 2    | 1    | none remaining at the plan/source-review level                                                                             | forward | none                                           |

This review changes no runtime policy, implementation, frozen evidence, or
external repository contract.

Final review validation: targeted Prettier, the tracked-document link check,
and the direct checker across all three research reports passed (123 local
links, 112 source-line references). The fresh full gate again exited 1 at
formatting on the same 116 untouched `.reasonix` files; later stages did not
run. Fresh offline Cargo metadata again exited 1 for missing `reqwest`. These
results do not establish a fresh Rust compile/test or runtime proof.
