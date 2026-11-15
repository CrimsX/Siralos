# Siralos reference fusion study

Research date: 2026-11-03. Local source baseline: `07ee812`.
Scope: reference research and the user's clarified product direction. No
implementation or dependency installation is requested by this study.

**Clarified direction: a standard minimal harness that users customize through
plugins, backed by a flake-inspired package/build/composition format for
reproducible builds and clean dependency management. Siralos should also be able
to help author plugins against that standard.** DeepSeek supplies the
composition philosophy; Pi supplies focused interaction and context patterns.
The previous reading reduced the flakes inspiration too far to configuration
inspection and optional Nix packaging.

This makes the plugin author/build/compose workflow a central design target.
The user's workspace permission explorer controls what the resulting harness
may access. A small privileged Host can retain enforcement and lifecycle
guarantees while optional functionality moves into user-selected packages.
This is a stronger extension direction than the initial study proposed, to be
evaluated alongside the [repository audit](2026-11-03-harness-simplification-audit.md).

This is a synthesis of selected patterns, not a proposal to merge source trees.
Recommendations below are inferences from the cited primary sources and the
local code, rather than upstream endorsements or measured performance results.

**1. Source scope and version limits.**

The exact repositories studied are
[deepseek-ai/deepseek-harness](https://github.com/deepseek-ai/deepseek-harness)
and [earendil-works/pi](https://github.com/earendil-works/pi). Nix material comes
from the official Nix reference manual and nix.dev.

The repository pages and selected implementation/docs were inspected through
live browsing. Upstream branch URLs are mutable. GitHub pages displayed short
head identifiers `8bd0733` and `7dc38ff`, but browser-cache inconsistencies and
unavailable immutable source endpoints prevented a verified uniform snapshot.
Treat the linked `master`/`main` pages as dated observations, not a digest-bound
upstream baseline. No upstream code was installed, cloned, or executed.

The local comparison uses the actual CLI/tool path, profile and lock adapters,
skill projection, context wiring, and the accepted lean model in
[ADR 0036](../adr/0036-lean-product-composition-and-extension-model.md).

**2. What to borrow from each reference.**

| Reference                  | Useful pattern                                                                                         | Siralos application                                                                     | Avoid importing                                                                                         |
| -------------------------- | ------------------------------------------------------------------------------------------------------ | --------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------- |
| Pi                         | Understandable default tools, one working loop, progressive context, responsive terminal interaction   | A small model-facing tool surface and one Host session shared by presentations          | Ambient extension authority, automatic acquisition, session trees or additional runtimes without demand |
| DeepSeek Harness           | User-composed harness functionality, selected plugin loadouts, inspectable effective composition       | A minimal standard harness that users extend and configure through one plugin ecosystem | Ambient authority or replacing enforcement merely because behavior is extensible                        |
| Nix flakes                 | Standard input/output packaging, locked build dependencies, reproducible build recipes and composition | A first-class plugin package/build format plus locked custom-harness composition        | Treating version strings alone as build reproducibility or package identity as authority                |
| User's permission explorer | Read/Edit controls over a familiar file tree and explicit outside-folder approval                      | A concrete control surface for effective Host policy                                    | UI-only restrictions or a claim that command names constrain child-process file access                  |

**3. Pi: borrow the working product path and context discipline.**

Pi's CLI defaults to read/bash/edit/write, while its source also provides other
tools. Current integrations include additional built-in extension paths; the
whole repository should not be described as a four-tool implementation.
The useful lesson is a comprehensible selected surface.
[Tool constructors](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/src/core/tools/index.ts),
[CLI tool selection](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/cli.md#tools).

Its agent loop streams an assistant response, prepares and validates tool calls,
executes them through a common path, and continues or settles. This supports a
single visible production path rather than several parallel execution models.
[Agent loop source](https://github.com/earendil-works/pi/blob/main/packages/agent/src/agent-loop.ts).

The skill pattern is especially applicable: advertise names/descriptions and
locations, then load a full Skill when needed. The model can miss a relevant
Skill, so explicit invocation is also available.
[Skills guide](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/skills.md),
[index formatter](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/src/core/skills.ts#L324-L361).

Siralos currently puts the complete bodies of selected Skills into one stable
guidance segment. Replacing that eager inclusion with a small selected-Skill
index plus explicit loading is a concrete experiment, not a reason to build a
new memory subsystem. Preserve content identities, source authority, output
bounds, and the rule that guidance cannot grant capabilities.
[Current skill projection](../../crates/siralos-cli/src/interactive/display.rs#L454).

Pi separates retained session entries from the messages projected to the model.
Compaction produces a summary plus a retained recent span and preserves paired
tool calls/results; it has explicit failure/recovery behavior.
[Compaction reference](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/compaction.md).
That is a useful model for bounded context reduction. Persistent branch trees,
cross-session storage, and general durable task/document runtimes are separate
features, not prerequisites for adopting the context pattern.
[Session projection source](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/src/core/session-manager.ts#L436-L477).

For interaction, study steering, follow-up queues, interruption, expandable
tool output, and concrete file selection. Multiple presentation modes share
the underlying session mechanisms.
[Terminal usage](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/usage.md),
[CLI integration](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/cli-integration.md).
Siralos already shares composition across its frontends; improve that existing
seam rather than introducing another session engine.

There are important trust differences. Pi explicitly says it has no built-in
filesystem/process permission boundary and normally uses the launching user's
permissions. Project trust governs resource loading, rather than permissions
for each tool call. Executable extensions have process authority.
[Security guide](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/security.md),
[extension contract](https://github.com/earendil-works/pi/blob/main/packages/coding-agent/docs/extensions.md).
Those choices do not satisfy the user's requested Read/Edit scope and outside
access approvals. Likewise, example permission-gate extensions are examples,
not evidence of comprehensive confinement.

**4. DeepSeek Harness: user-composed functionality around a minimal base.**

DeepSeek's architecture makes the loop, session log, tools, and adapters
replaceable Cordis plugins. Its documentation explicitly describes the absence
of a privileged core, with layered profiles and bundles.
[Architecture](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/architecture.md).
The important inspiration is that users can select, configure, replace, and
author functionality around a standard base. The plugin package/build format
should make that customization reproducible and shareable. A fixed Host can
retain permission and effect authority while more product behavior becomes
composable; exact extension points need design. Importing the entire Cordis
ownership model is not required to pursue this philosophy.

The boot support can preview effective configuration and report incompatible,
skipped, failed, or required components. Different selected profiles can launch
different presentations over common facilities.
[Boot/profile documentation](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/boot/app-boot/README.md).
For Siralos, make it easy to answer what will run and why, without copying
ordered patch algebra, hot reload, general includes, or executable configuration.

Its permission UI distinguishes current-session state from future defaults.
The UI submits a Host operation and renders the confirmed effective state.
This is a useful pattern for a Siralos permission explorer; DeepSeek's presets
are not the proposed per-file Read/Edit controls.
[Permission UI](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/client/ui-permission-presets/README.md).

The filesystem-policy implementation fences mutations but passes reads through
in every mode. Its source explicitly distinguishes trusted file-tool policy
from OS confinement of untrusted process code and records an accepted race
limitation for that threat model.
[Filesystem policy source](https://github.com/deepseek-ai/deepseek-harness/blob/master/packages/fs/fs-sandbox/src/index.ts).
Do not copy those read or race assumptions into a stronger Siralos permission
promise. Its process sandbox is a separate mechanism with documented limits.
[Process sandbox documentation](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/subsystems/sandbox.md).

Optional compaction, source-bearing summaries, paired tool transcripts, and
failed/cancelled-attempt visibility are useful patterns.
[Compaction](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/subsystems/compaction.md).
The session design also illustrates deriving several views from one recorded
observation stream.
[Session subsystem](https://github.com/deepseek-ai/deepseek-harness/blob/master/docs/subsystems/session.md).
Adopt consistent projections; Siralos need not adopt the entire append-only
event-reconstruction architecture, which its accepted context rules reject.

**5. Flakes: a standard plugin package, build, and composition format.**

A flake declares inputs and outputs. Its lock maps requested inputs to resolved
revisions/content identities, including transitive inputs.
[Flake reference and lock semantics](https://nix.dev/manual/nix/2.35/command-ref/new-cli/nix3-flake.html).
Useful adjacent operations expose metadata, show available outputs, validate
them, and update selected inputs.
[Metadata](https://nix.dev/manual/nix/2.35/command-ref/new-cli/nix3-flake-metadata.html),
[show](https://nix.dev/manual/nix/2.35/command-ref/new-cli/nix3-flake-show.html),
[check](https://nix.dev/manual/nix/2.35/command-ref/new-cli/nix3-flake-check.html),
[update](https://nix.dev/manual/nix/2.35/command-ref/new-cli/nix3-flake-update.html).

For the user's clarified direction, the useful pattern is:

```text
plugin source + declared dependencies/toolchain + build recipe
                            |
               resolve and lock exact inputs
                            |
               build and verify the artifact
                            |
          compose selected plugins into a custom harness
                            |
           activate with explicit user-granted permissions
```

The proposed standard should describe a plugin's identity, source inputs,
dependency/toolchain requirements, build steps, supported targets, expected
outputs, Host compatibility, contributed functionality, requested permissions,
and checks. A generated lock should record the exact resolved build-input
closure. A separate composition declaration selects plugins and their settings
to recreate the user's customized harness.

These are proposed responsibilities, not a frozen schema or a claim that the
current manifest already implements them. The format and build executor must
work together: reproducibility requires controlling the relevant toolchain,
transitive inputs, environment, platform, and nondeterministic build inputs.
Pinning direct version strings alone does not establish identical outputs.
Compare artifact hashes from independent clean builds before making that claim.

The standard can wrap Cargo/npm or another existing build mechanism; its
purpose is a consistent plugin contract, not a replacement for every language's
package manager. Ordinary build dependencies belong in the locked closure.
Runtime plugin-to-plugin dependencies are a distinct design decision and need
not bring in a general dependency-injection or hook framework.

Siralos should be able to generate a plugin project, produce its declaration
and lock, run approved builds/checks, explain the resulting contributions and
permissions, and offer activation. Generated source is ordinary proposed code;
successful compilation does not authorize loading or grant permissions.

The current [module manifest](../../crates/siralos-adapters/src/module/manifest.rs#L59)
describes a package, optional component, and UI specs; it does not yet describe
this build pipeline. The [current WIT interface](../../crates/siralos-adapters/wit/module-abi.wit#L18)
also does not establish a general tool/UI contribution contract. Delivering one
useful authored plugin end to end would test the proposed standard better than
adding further dormant framework types.

The current Siralos lock is narrower: session verification intentionally binds
authority/modules and excludes provider/model/endpoint routing. It is advisory,
and no production operation writes the lock.
[Current verification](../../crates/siralos-cli/src/interactive/profile.rs#L65),
[lock adapter](../../crates/siralos-adapters/src/lockfile.rs#L1).
If useful resolved component inputs are added, make their identities and update
behavior explicit. Do not present the existing file as complete reproducibility.

Keep four meanings distinct, without building four management frameworks:

| Information                  | Purpose                                                                               |
| ---------------------------- | ------------------------------------------------------------------------------------- |
| Portable declaration         | Desired provider/model configuration and selected Skills/Modules                      |
| Resolved input identities    | Exact component/resource versions or digests that can actually be established         |
| Trusted local grants         | What this user permits on this machine; not authority supplied by a cloned repository |
| Context and run observations | What the model saw and what happened, including external nondeterminism               |

A locked resource does not grant permission. A model identifier does not pin
undisclosed provider internals, and a reproducible environment does not make
fresh model answers identical.
[Siralos identity/reproducibility direction](../adr/0036-lean-product-composition-and-extension-model.md#L282).

Nix pure evaluation constrains expression evaluation; build sandboxing is a
separate mechanism. `nix develop` supplies a build environment and starts a shell
or selected command. None of that establishes Siralos's requested interactive
file-access approval behavior.
[Evaluation/build settings](https://nix.dev/manual/nix/2.35/command-ref/conf-file.html#conf-pure-eval),
[development environments](https://nix.dev/manual/nix/2.35/command-ref/new-cli/nix3-develop.html).

The format is the primary inspiration. Whether actual Nix is a build backend
is a separate implementation choice: the official supported-platform list covers
Linux/macOS, and flakes remain documented as experimental.
[Platforms](https://nix.dev/manual/nix/2.35/installation/supported-platforms.html),
[flake status](https://nix.dev/concepts/flakes).
Native Windows support must be considered when selecting the build executor;
it does not reduce the importance of the plugin package/build format itself.

Pi already has a Nix packaging path, but explicitly says runtime model-catalog
data may overlay newer information. This is a useful example of separating
build pinning from mutable runtime observations.
[Pi Nix workflow](https://github.com/earendil-works/pi#run-with-nix),
[flake source](https://github.com/earendil-works/pi/blob/main/flake.nix).
NixOS/profile generations and rollback are adjacent concepts, not a guarantee
provided by a flake lock itself.
[Profile rollback](https://nix.dev/manual/nix/2.35/command-ref/new-cli/nix3-profile-rollback.html).

**6. The coherent Siralos product this suggests.**

The following is a proposed direction, not a description of shipped behavior:

1. **Open a folder into one workspace session.** Show the applied provider/model,
   selected guidance/modules, and relevant configuration diagnostics. Preserve
   one application loop and the existing three-crate dependency direction.
2. **Use the file tree to control scope.** Read/Edit selections have visible
   folder inheritance and exceptions. Blocked items remain blocked. An outside
   location needs an explicit approval describing the target, operation, and
   lifetime. An approved external location becomes a separate visible grant;
   it does not silently enlarge the original workspace.
3. **Show requested and effective configuration.** The same inspector explains
   loaded guidance, tool availability, declined grants, local requirements, and
   lock drift. UI state follows the Host's decision. A project profile requests
   behavior; trusted user choices supply authority.
4. **Make model context tangible.** Display included instructions, Skill bodies,
   file material, summaries, and their source/budget. Eligible files are not
   automatically loaded. Prefer explicit search/read and on-demand Skills over
   startup scanning plus an unproven importance scheduler.
5. **Keep interaction focused on work.** Conversation, file scope, proposed diff,
   approvals, cancellation, and concise status are the primary surfaces. A file
   tree can be a pane in the existing terminal frontend. A later local Web UI
   can consume the same Host session if the user chooses that product scope;
   no second runtime is needed.
6. **Make plugin authoring and composition an ordinary workflow.** Users can
   request a capability, have Siralos author a plugin against the standard,
   resolve/build/check it, inspect the result, and choose to activate it. They
   can share the package declaration and locked composition to reproduce their
   customization. Godot is one possible specialization. The Host retains
   permission decisions, stale-state checks, and effect authority.

The permission design is more specific than either reference. Applying it only
to direct read/write tools would leave leaks through search, directory listing,
context collection, cached excerpts, or summaries. Every such producer must
consult the same effective scope. Revocation can prevent future access and
require rebuilding future context; it cannot recall material already sent to a
provider. Where derived material cannot be reliably attributed to permitted
sources, invalidate that material rather than claim selective removal.

Use a small record of contributing sources per request/summary where needed;
this does not require a universal context graph. Permission grants also need a
visible lifetime so approval of one read does not imply future writes or sibling
directory access.

For build/test/shell processes, the promised file scope still needs actual
process-level enforcement. Permission popups authorize a request; they do not
intercept a child program's system calls. The references support keeping this
distinction explicit. This study neither selects nor proves a replacement
execution backend, and cannot establish that arbitrary denied child accesses
will produce resumable approval popups.

**7. Concrete improvements and their order.**

| Priority | Improvement                                                      | Useful result                                                                                                      | Existing Siralos starting point                                                                      |
| -------- | ---------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------- |
| First    | Define the plugin package/build/composition contract             | A standard way to declare sources, dependencies, toolchains, outputs, contributions, compatibility and permissions | Existing Module manifest, ABI, TOML profile and lock concepts                                        |
| First    | Prove one useful plugin end to end                               | Author, lock, build, test, inspect and explicitly activate a real customization                                    | Current lifecycle/digest checks plus a useful contribution interface                                 |
| First    | Consolidate the minimal working harness                          | One understandable default loop/tool surface, with optional functionality in packages                              | Existing application session; remove redundant live tool exposure and extract replay-only frameworks |
| First    | Design the permission explorer and shared path-scope enforcement | Visible Read/Edit scope and outside-location approvals for the composed harness                                    | Existing policy, approval, containment, worker and TUI seams                                         |
| Next     | Inspect effective composition and locked inputs                  | Explain what a customized harness contains and how to reproduce or update it                                       | Profile composition and existing module identities; expand the advisory lock deliberately            |
| Next     | Load selected Skills progressively                               | Detailed guidance enters only when useful                                                                          | Existing Skill catalog and selected-body projection                                                  |
| Next     | Establish a simple retrieval/compaction baseline                 | Compare context usefulness and cost on real tasks                                                                  | Bounded history, read/search, and tool-pair/provenance guarantees                                    |

The permission scope is an architectural decision needing a concrete design,
including command enforcement, before implementation. These priorities do not
authorize edits to the existing security contract or activate new capabilities.

**8. What the fusion should deliberately leave out.**

Keep the kernel small while making plugin build/composition a first-class
product workflow. A locked build-input closure is part of that goal; copying
every upstream lifecycle, persistence, and configuration framework is not a
prerequisite. Retain the earlier audit's removal candidates: disconnected
task/planning/executor frameworks, permanently unavailable runtime contracts,
historical replay vocabulary in product crates, and stale mandatory status
documents. Separate real host guarantees from those compatibility obligations.

Do not add general Hooks, a workflow engine, agent teams, automatic package
installation, an ambient memory service, or arbitrary configuration execution
merely to implement this standard. Use existing dependency/build mechanisms
behind the common plugin format where practical. The accepted
Host/Profile/Context/Skill/Module vocabulary is a starting point; build and
composition requirements need explicit design rather than automatic rejection
under the earlier, narrower interpretation.

Recorded-provider regression tests can exercise the actual live loop and effect
gates; coding-task evaluations separately assess usefulness, cost, and outcome.
Upstream snapshot testing is a useful example of that separation, not evidence
that an imported architecture improves Siralos.
[DeepSeek snapshot test configuration](https://github.com/deepseek-ai/deepseek-harness/blob/master/vitest.snapshot.config.ts).

**9. Verification ledger and unresolved work.**

The Truth-Loop criterion is an evidence-backed synthesis with accurate source
scope and no implied implementation. This inquiry uses one coherent pass plus
up to two factual repairs; source inspection is the evidence level.

| Criterion                                                                  | Evidence/check                                                                    | Result                                                          |
| -------------------------------------------------------------------------- | --------------------------------------------------------------------------------- | --------------------------------------------------------------- |
| Inspect the exact user-linked repositories                                 | Live primary README, documentation, and selected implementation at the URLs above | pass for source inspection; uniform immutable snapshots unknown |
| Ground flake claims in primary sources                                     | Official Nix manual/nix.dev pages, plus Pi's actual flake/workflow                | pass for documented semantics; no Nix execution                 |
| Compare with current Siralos rather than slogans                           | Current profile/lock/Skill/tool source and ADR 0036; prior source-backed audit    | pass for source comparison                                      |
| Preserve the user's permission explorer and outside-access approval intent | Proposed product flow and explicit process-enforcement distinction                | pass as a recommendation; not implemented or security-verified  |
| Establish better performance, task success, or an alternative sandbox      | No comparative execution, benchmark, or enforcement probe                         | unknown; not claimed                                            |

Formatting, local documentation links, and source-target checks are validated
before handoff. Product code, existing canonical documentation, dependencies,
and trusted local permission state remain unchanged.

Observed checks: `npm run check:docs` exited 0, the report passed its targeted
Prettier check, and all local source/document targets resolved, including
referenced line bounds. There are 33 external primary-source links; these cite
the inspected references, not an automated external-link integrity proof.
`npm run check` was attempted and exited 1 at formatting because 116
pre-existing files under the untracked `.reasonix` directory do not match
Prettier. Those files were untouched and later full-gate stages were not reached.
