# Siralos roadmap

Siralos keeps six public product stages. Stages 1–3 are historical/current
product milestones; future stages 4–6 follow the lean vision freeze in
[ADR 0036](docs/adr/0036-lean-product-composition-and-extension-model.md)
(Stages 4–6 remain staged product direction subject to evidence, not
guaranteed implementation commitments). A stage can have its contracts and
adapters implemented while still being operationally incomplete because an
unsafe filesystem or process boundary intentionally fails closed.

## Status vocabulary

- **Implemented surface** — contracts, adapters, commands, architecture rules,
  and deterministic tests exist.
- **Operational** — the capability executes end to end under its required
  security boundary.
- **Intentionally unavailable** — the entry point returns `unavailable` before
  execution, approval, mutation, checkpoint creation, or cleanup.

## External verification status

External workflows have run, but they do not verify the current working tree.
As of 2026-09-24, the GitHub Actions API records 230 Rust CI runs, including
eight historical successes. That directly contradicts any claim that CI has
never executed. A historical conclusion is evidence only for that run's exact
commit and workflow definition; it says nothing about later local or unpushed
work.

The latest recorded runs are not green. The latest `origin/main` Rust CI run,
`35184854206` at `b241c69cf1d23c3c05115462bec9dba5b295db50`, failed in the
MSRV, Linux formatting, Windows harness, and macOS test jobs. The latest
scheduled assurance run, `35582664917`, also failed. The one successful Tier-1
dispatch is dated and precedes the current harness and Godot layout; it is not
evidence for this tree. CodeQL is a scanning signal, not the canonical quality
gate.

The current in-flight working tree is not present on `origin/main` and has no
external run. Its status is **unverified**, not passing. A push is a prerequisite
for external evidence but is not itself a pass; this file may record a current
result only after the canonical workflows succeed on the exact revision being
claimed. The release workflow is also not registered on `origin/main`, has never
executed, and no release has been published.

## Current position

- Stage 1 has a broad implemented surface but is not operationally complete.
  Workspace mutation, undo, command execution, private run directories, and Git
  inspection fail closed. The reason is a **ported-parity decision, not a
  language limitation**: the Rust implementation was ported to byte-match a
  frozen TypeScript oracle that also lacked an identity-bound commit primitive,
  and the corpus pins that outcome
  (`tests/differential/corpus/workspace-apply.apply-unavailable.json`,
  `tests/differential/corpus/workspace-prepare.unavailable.json`). Reopening any
  of these is a deliberate, reviewed oracle amendment. A footnote here once
  blamed Node; that was true of the removed TypeScript tree and is obsolete.
- Stage 2's Godot/GDScript contracts and orchestration are implemented, with
  static discovery and project inspection available. Engine execution,
  recovery mirrors, diagnostics, LSP startup, change application, validation,
  and quality execution remain intentionally unavailable for the same identity
  reasons.
- Stage 3 is complete: milestones 1–11 are implemented and tested. The
  cross-cutting Content Identity & Delta Verification milestone (ADR 0028)
  is implemented: typed canonical artifact digests, digest-bound
  TaskContract/TaskPlan identity and plan approvals, execution-input /
  guidance / tool-surface / review-input / acceptance-evidence manifests,
  semantic deltas, and explicit staleness rules. The cross-cutting
  Deterministic Execution & Reproducibility milestone (ADR 0029) is
  implemented: explicit clock/randomness/ordering ports, environment and
  reproducibility manifests, deterministic validation/acceptance/retry
  decisions, concurrency normalization, deterministic discovery with an
  ownership index, a nondeterminism audit, and a determinism doctor area. The Interpretable
  Context Architecture extension (ADR 0030) is implemented: formal context
  classes, typed PhaseContracts with narrowing-only authority, digest-bound
  artifact envelopes and dependency manifests, targeted incremental staleness,
  provenance with deterministic why-diagnostics, phase-driven projection, and
  recording-only source-integrity signals. The Runtime
  Readiness & Operational Resilience milestone (ADR 0031) is implemented:
  causal run identity, RunManifest, side-effect policy and run-owned
  boundaries, artifact budgets/retention, the failure taxonomy, process
  supervision, cancellation/reconciliation, the fail-closed readiness
  manifest, the deterministic fault-injection harness, and doctor
  readiness reporting — stopping at the Stage 4 execution boundary.
- The cross-cutting executor briefing foundation (ADR 0022) is implemented:
  a versioned Execution Contract, milestone manifests (S3M8, S3M9, S3M10,
  and S3M11 have real validated manifests), evidence-backed milestone
  acceptance, the Executor Context Pack, the deterministic Executor Brief
  Compiler, and the `/brief` / `/milestone` inspection commands. It is not
  a roadmap stage.
- **Stage 3R is active.** R1 (Siralos rename + Rust engineering standard +
  domain-neutral Rust foundation, ADR 0032) is complete. R2
  (Differential Behavioral Harness, ADR 0033) is complete: the audit
  remediation gate runs the scenario corpus against the TypeScript
  reference and the Rust candidate under symmetric bounded supervision,
  semantically compares typed canonical outcome records, emits a
  digest-bound per-commit migration audit, and gates remediation —
  its first subjects (state-dir resolution, product version identity)
  hold parity, and the audit drove real drift remediation in
  `siralos-adapters::paths`. R3 (Domain-Neutral Core) is complete: the
  host-owned task kernel in `siralos-core` (revisioned contracts with
  the reference digest contract, authoritative task state, lifecycle
  transitions, bounded evidence, acceptance, completion gating, terminal
  immutability, activity, and progress) holds byte parity with the
  TypeScript reference across 17 differential `task-contract`
  scenarios. R4 (Generic Workspace / Project Foundation) is complete:
  `siralos-core` owns the validated workspace-relative path type, the
  bounded revision registry, prepared-effect and checkpoint contracts,
  and the typed unavailable Git disposition; `siralos-adapters` owns the
  canonical root and containment resolution, bounded exact reads,
  deterministic listing and search, fail-closed mutation preparation,
  checkpoint storage inspection/reconciliation, and the Git disposition
  boundary. The differential corpus gained 23 R4 scenarios across the
  `workspace-read`, `workspace-list`, `workspace-search`,
  `workspace-revision`, `workspace-prepare`, `checkpoint`, and
  `git-inspection` subjects; all required applicable scenarios match and
  the complete local repository gate passes (corpus schema 3, corpus
  version 7, 47 scenario files). R4 hardening made the bounded exact reads
  EOF-verified on both implementations (a short read is never treated as
  EOF, a partial prefix never becomes whole-file identity, and size
  boundaries are explicit) and made checkpoint source-path inspection fail
  closed on any escape. R5 (Generic Language Intelligence) is complete:
  `siralos-core::language` owns the one-based position/range model,
  the bounded sanitized diagnostic model with deterministic
  dedup/ordering and explicit truncation, generic symbol/definition/
  reference query models, the language-neutral structural-document
  representation with the deterministic advisory summary formatter,
  typed validation result semantics (source-invalid never conflated with
  infrastructure failure), reference-extracted generic limits, and R4
  revision binding; `siralos-adapters::language::uri` owns the generic
  language-service URI mapping. The TypeScript reference gained matching
  generic language modules that the Godot adapters now consume. The
  structural representation is language-neutral by construction
  (cross-language kinds, opaque attributes, generic summary wording; no
  GDScript/Godot semantics in `siralos-core::language`), and the
  GDScript scanner/summary remain the TypeScript reference for R8/R9.
  The differential corpus gained 16 scenarios across the
  `language-diagnostics`, `language-structure`, and
  `language-definition` subjects (corpus version 9, 63 scenario files);
  all required applicable scenarios match. R5 ports no GDScript/Godot
  parsing, no LSP transport, no process execution, no provider tools,
  and no Module architecture. R6 (Minimal Module Capability Architecture
  and Synthetic Conformance Module) is complete: `siralos-core::module`
  owns the domain-neutral lifecycle/capability semantics (validated
  package identity with exact digest and versioned ABI, the explicit
  absent/installed/enabled/active state machine, Host-authoritative
  capability grants, exact activation binding, typed recovery-ready
  failures, and no implicit acquisition), `siralos-adapters::module`
  owns the production Component Model / WIT boundary (versioned
  `siralos:domain-abi@1.0.0` world, exact-byte digest verification,
  fail-closed ABI identity, resource bounds, trap containment, and
  host-mediated effects), and the deterministic product-neutral
  synthetic conformance module proves the boundary on the checked-in
  component bytes. The differential corpus gained 23 scenarios across
  the `domain-lifecycle` and `domain-capability` subjects (corpus
  version 11, 86 scenario files); all required applicable scenarios
  match, and the Rust Component conformance suite passes. R6
  remediation additionally bound every prepared activation to the
  lifecycle generation validated at preparation (a stale commit fails
  typed with `STALE_ACTIVATION`, mutating nothing and consuming no
  session id), so preparation can never outlive the lifecycle episode
  it validated. Activation identity is exact in all three dimensions:
  the request ABI must identify the installed package ABI (a
  Host-compatible request can never substitute for a differently
  declared package ABI) and must also satisfy Host compatibility, so
  every successful activation satisfies
  `ActivationBinding::matches(installed_package)` by construction.
  Prepared activations never carry authority across Host policy
  contexts: the final capability grant is recomputed at commit from
  the commit-time Host authority (a narrower final authority fails
  typed with zero mutation and zero session consumption; a wider one
  can never widen the request). R6
  implements
  no Plugin system and no Godot Domain. R7 (Provider, Tool-Loop,
  Projection, Configuration, and CLI Parity) is **Verified**: R7A behavior
  extraction and provider-protocol remediation are complete, and R7.1
  (Provider Contract + Deterministic Fake Provider + Bounded Single
  Model Turn parity) is complete (corpus version 13, 120 scenario
  files, 18 `provider-turn` scenarios at differential parity); R7.2
  (Application Tool Loop parity) is complete (corpus version 13, 120 scenario files, 16 `tool-loop` scenarios at differential parity, including authorization, displayInput UTF-16, and Tool-result status matrices). R7.3 Projection parity is complete and evidence-backed (13 projection/application integration tests plus 11 required `context-projection` scenarios). R7.4 Configuration parity is complete and evidence-backed (2 required `user-config` scenarios, corpus version 15, 133 scenario files). R7.5 `/context` and `/tools` CLI rendering is complete and evidence-backed (deterministic real-session composition over the existing projection and Tool authority seams, 51 focused Rust CLI tests (10 sanitize) plus TypeScript oracle coverage; advisory P2 filed and closed); R7 is **Verified** at `61fbf997d781`. Stage 3R R8 — Optional Godot Stage-2 parity (discovery/profiling, recovery contracts, version-bound API knowledge, GDScript check-only diagnostics, bounded LSP, read-only scene/resource intelligence) is **complete and evidence-backed**: six surfaces ported across `siralos-core::godot` and `siralos-adapters::godot`, corpus **version 16, 155 scenario files**, all five frozen differential subjects (`godot-discovery` ×4, `godot-knowledge` ×5, `godot-diagnostics` ×4, `godot-lsp` ×4, `godot-scene-resolve` ×5) at required parity — **150/150 applicable required scenarios** (4 platform skips); the fail-closed posture is mechanically preserved (zero spawn paths in any Godot module); R8 is **Verified** at `c075b3cf5e52`. Stage 3R R9 — Optional Godot Stage-3 parity (review context & impact intelligence, prepare-only scene/resource mutation contracts, the deterministic unified `/develop` core) is **complete and evidence-backed**: three surfaces ported across `siralos_core::godot::{impact, scene_mutation, development}` and `siralos-adapters::godot::scene_mutation`, corpus **version 17, 167 scenario files**, all three frozen subjects at required parity (`godot-review-context` ×4, `godot-mutation-prepare` ×4, `godot-develop-plan` ×4) — **162/162 applicable required scenarios**; apply/checkpoints stay typed `unavailable`; R9 is **Verified** at `1623e800f8034`. Stage 3R R10 — H1/H2/ICM/H3 runtime-readiness parity — is **complete and evidence-backed** as one Verified milestone with three ordered, entry-reviewed sub-slices: R10a H1 content identity + H2 determinism/replay (`siralos_core::identity` extended, `siralos_core::determinism`; corpus **version 18, 182 scenario files**, 177/177 applicable required parity), R10b ICM phase contracts / dependency manifests / staleness / provenance (`siralos_core::context`; corpus **version 19, 195 scenario files**, 190/190), and R10c H3 runtime readiness — causal identity, manifest-bound budgets, the pure supervisor lifecycle and 13-kind failure taxonomy, harness-owned fault injection under the controlled clock, and the fail-closed readiness doctor (`siralos_core::runtime`; corpus **version 20, 210 scenario files**, 205/205); no real process is ever launched and effect-boundary/security/recovery/cross-platform closure remains R11; R10 is **Verified** at `a456afb71ab64c5504cd19e8eb7988d32d60a9dc`.
- Stages 4, 5 and 6 are Verified.

## 1. Harness foundation

Goal: a provider-neutral interactive harness with explicit authority,
bounded data flow, deterministic diagnostics, and fail-closed host effects.

Implemented surface:

- npm workspaces, strict TypeScript, ESM, project references, Vitest, ESLint,
  formatting, architecture checks, and the interactive CLI
- provider port, deterministic fake provider, strict bounded provider/tool loop,
  transcript correlation, cancellation, and terminal sanitization
- read-only workspace inspection with canonical containment and traversal bounds
- capability policy, built-in profiles, approval contracts, sandbox backend,
  child-environment filtering, and live conformance commands
- mutation/checkpoint/undo, process, and Git inspection contracts plus their
  truthful diagnostics and fail-closed adapters

Operational exit remains blocked until Siralos can bind create, replace, delete,
cleanup, and executable launch to the exact objects validated and approved. The
current runtime must not re-enable pathname-based approximations.

## 2. Godot script-development MVP

Goal: safely understand and modify GDScript with engine-derived validation.

Implemented milestones:

1. Godot executable discovery, SHA-256 fingerprinting, deterministic selection,
   static `project.godot` profiling, and bounded executable-content inventory
2. Recovery-probe contracts, risk manifests, one-time approval model, diagnostic
   normalization, and truthful unavailable reporting
3. Version-bound Godot API knowledge models, dump parser/index, search, and lookup
4. GDScript check-only contracts, script hashing/enumeration, and diagnostic
   normalization
5. Bounded LSP framing/client, URI mapping, normalized language features, and
   session lifecycle contracts
6. Exact change-set development workflow with separate approvals, checkpoints,
   validation evidence, repair bounds, and integrity checks
7. Deterministic quality gates, warning/convention policy, independent
   fresh-context review, and bounded re-review

Available today: executable discovery and static project inspection without
opening, importing, or running the project.

Intentionally unavailable today: engine probes, recovery mirrors, API-dump
generation, check-only execution, LSP startup, change-set application, process
validation, and the quality stage. Stage 2's operational exit is therefore not
met, even though its contracts and injected-fake behavior are implemented.

## 3. Godot-native development MVP

Goal: move from script-oriented orchestration to structured Godot-native
understanding and, later, safely validated scene/resource changes.

Implemented foundations:

1. **Task Runtime** — bounded revisioned `TaskContract`, authoritative
   single-owner `TaskState`, evidence-backed completion, terminal-state
   invariants, progress/stuck detection, immutable runtime snapshots, and typed
   activity records
2. **Context, Tool, and Evidence Projection** — stable/contextual/volatile
   context, available/gated/hidden tool projection, bounded sanitized evidence,
   context pressure handling, and stale async-result rejection
3. **Workspace Revisions and Structural Reads** — opaque SHA-256 revision
   handles, stale-state rejection, exact/structural/summary reads, deterministic
   GDScript extraction, and revision-aware evidence
4. **Project Instructions and Knowledge** — scoped instruction precedence,
   protected behavioral configuration, immutable knowledge revisions,
   provenance/confidence/freshness, bounded retrieval, and authority separation
5. **References and Research** — structural workspace/reference/research
   separation, immutable reference identities, bounded reference tools,
   policy-gated HTTPS sources, service-enforced exact task/revision binding, and
   explicit provenance
6. **Self-Reference and Capability Doctor** — host-generated installed-runtime
   documentation, authoritative command catalog, typed capability snapshots,
   offline read-only diagnostics, safe reports, and trustworthy exit codes
7. **Host-Controlled Planning** — deterministic `none | light | full` routing,
   read-only fresh-context planner, strict bounded provider turns, immutable
   plan revisions, verified touchpoints, exact plan approval, and a pre-executor
   acceptance/staleness gate
8. **Read-Only Scene and Resource Intelligence** — bounded `.tscn`/`.tres`
   parsing (hand-written tokenizer + conservative Variant parser), revision-bound
   semantic models (`GodotSceneModel`/`GodotResourceModel`), distinct
   parent/owner and inheritance/instancing relationships, document-local
   subresources, preserved UID identity, signal connections, groups, script
   attachments, project settings/autoload/input-action intelligence, a small
   revision-aware relationship index, read-only `godot.inspect_scene` /
   `godot.inspect_resource` / `godot.dependencies` tools, `[Scene evidence]`
   context projection, and planning touchpoints with scene/resource evidence —
   all static and process-free
9. **Review Context and Impact Intelligence** — bounded evidence-backed
   `ReviewContextManifest` derivation (primary changes, related surfaces,
   inherited/instantiated impact, signal consumers/producers, test surfaces,
   autoload dependencies, regression areas, recommended validation with honest
   `runtime_evidence_unavailable` classification) feeding planning and
   independent review context (ADR 0025)
10. **Approved Scene and Resource Mutation** — typed scene/resource mutation
    operations, immutable prepared mutations bound to the exact source
    revision, complete previews, revision-bound one-time approval, checkpoints
    before mutation, deterministic structural serialization, post-apply
    reparse and semantic verification, prepare-only provider tools, and no raw
    `.tscn`/`.tres` text-edit fallback (ADR 0026)
11. **Unified Godot-Native Development Workflow** — one host-owned
    `/develop` loop for script-only, native-only, and bounded mixed tasks:
    deterministic surface routing, unified multi-target change sets with
    per-target revision/fingerprint/approval/verification retention, derived
    dependency-based apply ordering, one checkpoint-then-apply batch
    revalidating every target before any write, per-surface verification
    (GDScript parser/fresh-LSP; native reparse/semantic), cross-surface
    consistency with honest runtime-only disclosures, impact-driven
    validation, read-only independent review, bounded repair with fresh
    artifacts only, host-observed acceptance, and structured blocked
    dispositions (ADR 0027)

## 3R. Rust migration

Goal: migrate the Siralos product to an idiomatic Rust implementation
while the TypeScript implementation remains the behavioral reference
(migration oracle) until later 3R milestones retire it.

Implemented (R1 — Siralos Rename + Rust Engineering Standard +
Domain-Neutral Foundation, ADR 0032):

- The project identity is **Siralos** everywhere (CLI `siralos`,
  environment prefix `SIRALOS_`, state directory `~/.siralos`, npm scope
  `@siralos`); an identity ratchet (`npm run check:identity`) prevents
  regressions, with narrow documented exclusions only for the
  verification mechanism itself.
- The TypeScript implementation is preserved and renamed; it is the
  Siralos behavioral reference. Behavioral parity is explicitly
  distinguished from structural parity; refactoring during porting and
  evidence-driven optimization are required policies.
- The authoritative **Siralos Rust Style & Engineering Guide**
  (`docs/development/RUST_STYLE.md`) governs all Rust code: edition
  2024, rustfmt (max_width 79) and Clippy (`-D warnings`) as required
  gates, typed errors, deterministic ordering, no-UTF-8-assumption path
  handling, `#![forbid(unsafe_code)]`, and explicit dependency/async/
  concurrency policy.
- The domain-neutral Rust workspace exists: `siralos-core`
  (domain-neutral host semantics; compiles with no Godot domain present,
  enforced by `npm run check:rust`), `siralos-adapters` (infrastructure
  ownership), `siralos-cli` (the `siralos` binary). Dependency direction
  `cli → adapters → core` is machine-enforced; no placeholder or
  hypothetical domain crates exist.
- Optional-domain product policy: Godot is not installed, enabled,
  auto-detected, auto-recommended, or auto-downloaded by default; the
  user must explicitly request it. No marketplace or plugin ecosystem is
  implemented.

Implemented (R3 — Domain-Neutral Core, ADR 0036):

- The host-owned task kernel in `siralos-core`: revisioned immutable
  TaskContract with the exact reference content-digest contract
  (revision = lifecycle identity, digest = material identity),
  materialized authoritative TaskState with an explicit phase transition
  table, terminal immutability, bounded evidence bound to the exact
  contract revision/digest, host-owned acceptance (deterministic/review/
  user verification kinds with successful-outcome cross-checks), the
  completion gate, append-only activity records, and host-observed
  progress.
- The R2 differential harness gained 17 `task-contract` scenarios
  executed by both implementations (the TypeScript oracle runs the real
  reference via Node's native type stripping); all required applicable
  scenarios match byte-for-byte and the complete local repository gate
  passes (corpus schema 3, corpus version 5).

Implemented (R4 — Generic Workspace / Project Foundation):

- The domain-neutral workspace foundation in `siralos-core`: workspace
  identity and the validated workspace-relative path type (NUL,
  absolute, drive, and parent-traversal rejection; protected-path and
  behavioral-configuration classification), the reference bounds,
  deterministic revision handles and the bounded session registry
  (workspace/path/content bound; handles grant no authority), the typed
  prepared create/edit/delete effect models, the checkpoint model with
  operation-state invariants, undo planning, and reconciliation
  classification, and the read-only Git error/disposition contract.
- The workspace adapters in `siralos-adapters`: canonical root
  resolution, containment-safe path resolution (symlink/junction
  escapes rejected), bounded complete exact reads (EOF-verified; a
  partial prefix is never returned as complete) with whole-file SHA-256
  identity, deterministic bounded listing and search with the reference
  exclusions and truncation dispositions, the fail-closed
  mutation-preparation boundary (prepare/apply report unavailable;
  nothing is written, approved, or checkpointed), checkpoint storage
  inspection and startup reconciliation over the reference metadata
  layout (creation and retention capacity remain unavailable), and the
  typed unavailable Git inspection boundary (no enforcing process
  sandbox exists in the Rust candidate; Git is never spawned).
- The differential harness (ADR 0033) gained the R4 subjects
  `workspace-read`, `workspace-list`, `workspace-search`,
  `workspace-revision`, `workspace-prepare`, `checkpoint`, and
  `git-inspection` with 23 scenarios driven through the real reference
  tools/store/registry and the real Rust adapters; all required
  applicable scenarios match (corpus schema 3, corpus version 7, 47
  scenario files). R4 hardening added differential coverage for bounded
  complete reads at the exact size boundary, whole-file suffix
  identity, symlink and parent-symlink escape, and checkpoint path
  escape, with deterministic short-read regression coverage on both
  implementations. Deliberately unavailable effects (mutation
  application, new checkpoint creation, Git inspection) report the same
  typed outcomes on both sides.

Current: **Stage 4 is Verified** at `9566eee` — the frozen seven-step Controlled-Execution sequence (decision 08) is fully consumed (generic runtime execution + evidence at the v32 reconciliation; Godot runtime adapter `5bedf57`; visual evidence `4a250d8`; controlled interaction `42ee5ab`; QA workflows `a83c2a4`; run-profiling sessions `b206a4a`), with differential parity 259/259 applicable required at corpus v38/264 files, 25 digest-bound post-freeze expectation records, the pinned v32 oracle untouched, and zero spawn paths (decisions 41–46; map: `docs/wayfinder/siralos-roadmap.md`). The Stage 3R sequence that preceded it is also Verified: Stage 3R R13 is **Verified** (R1–R11 Verified as recorded above; R13 — Remaining TypeScript Surface Parity — is complete and evidence-backed: five slices at corpus v31, 236 files, 231/231 applicable required parity; local gate passes; fail-closed postures preserved. R13 **Verified** at 72e20be. **TypeScript archive removal is complete** per decision 40 at `5da5cde` (freeze v32 234/234, pinned at `tests/differential/evidence/typescript-freeze-v32/`, corpus v33 `01ba53a…`; live `apps/` + `packages/` removed, `npm run check` is now Rust + pinned differential). Previous R11
R11 — full differential, effect-boundary, security, recovery, and
cross-platform parity — is complete and evidence-backed: `workspace-apply`
and `recovery-taxonomy` landed at corpus version 23, 222 scenario files,
217/217 applicable required scenarios; the Tier-1 `tier1-evidence.yml`
dispatch at eea0029e70aae7248b3e1022c3be1cb669fd5a09 returned three green
platforms with digest-bound audits (217/217 applicable required parity on
each) and truthful loud sandbox skips; all six Tier-1 findings are closed,
with the macOS `SSH_AUTH_SOCK` finding recorded as an accepted deviation).
The complete internal sequence is recorded
in `docs/archive/RUST_MIGRATION.md`.

Stage 5 is Verified at `c2c30f0` — ten slices across decisions 47–56 (5.1 Profiles be030e3, 5.2 Profile Composition 4c562c8, 5.3 Context Controls ce3e7dc, 5.4 siralos.lock 0a6d592, 5.5 Plugin Selection 5e1b3e0, 5.6 Skills fcf61c5, 5.7 Session Plugin Activation Gate 926ac71, 5.8 Session Context Controls 6dc830e, 5.9 Session Lock Verification 6e38804, 5.10 Session Skill Consumption 579f1e9) with differential parity 299/299 at corpus v48/304, 65 expectation records, pinned v32 oracle untouched, zero spawn paths; decisions 47–57 annotated. Stage 6 is Verified at `e2c3540` — four slices across decisions 58–59 (6.1 Evaluation Corpus a79f613, 6.2 Workflow 0ba256f, 6.3 Proposal ddb18a4, 6.4 Packaging e2c3540) with differential parity 315/315 at corpus v52/320, 81 expectation records, pinned v32 oracle untouched, zero spawn paths; decisions 58–59 annotated and map’s Not-yet-specified fog is empty.

### Stage 4 — Controlled execution (realized)

Stage 4 is **complete and Verified** at `9566eee`. The
`docs/archive/stage4-entry-gate.md` 17/17 PASS re-evaluation held (R12 retired); the entry sequence froze seven
steps (decision 08) and every step is implemented, entry-reviewed, and
evidence-backed: generic Controlled Runtime Execution — sandboxed, bounded
process supervision under Siralos authority that produces structured runtime
evidence without granting unrestricted desktop or network access (the
fail-closed posture is mechanically preserved) — the Godot runtime adapter
specialization on that host
boundary, visual evidence, controlled interaction, QA workflows, and
run-profiling sessions. The Godot domain lives in the in-repo Plugin crate
the external Godot plugin crate (extraction landed per decision 37); `siralos-core`
stays domain-neutral.

## 4. Controlled execution

Stage 4 — Controlled Execution (lean vision, ADR 0036): generic
host-authorized runtime execution and structured runtime evidence, followed by
the optional Godot runtime adapter, visual evidence, controlled interaction,
QA workflows, and performance profiling where domain-owned. The generic
boundary comes first; the Godot adapter is a specialization, never the
boundary itself (ADR 0035).

Status: complete and **Verified** at `9566eee` — all seven realized steps hold differential parity at corpus v38 (259/259 applicable required, 25 digest-bound expectation records, pinned v32 oracle untouched) with zero spawn paths; recorded in decisions 41–46 and the Wayfinder map.

## 5. Composition

Stage 5 — Composition (lean vision, ADR 0036): Profiles (declarative working
configuration; the composition unit), portable locking (`siralos.toml` /
`siralos.lock` semantics), Context controls (Live / Pinned / Frozen;
show/explain/diff), Skills and the Skill Creator, capability-scoped Plugins,
Tools, Views where justified, and optional Domains contributed by Plugins.
Multi-agent functionality is not part of Siralos Core and is not committed
roadmap work (ADR 0036).

Status: complete and **Verified** at `c2c30f0` — ten slices across decisions 47–56 (5.1 Profiles be030e3, 5.2 Profile Composition 4c562c8, 5.3 Context Controls ce3e7dc, 5.4 siralos.lock 0a6d592, 5.5 Plugin Selection 5e1b3e0, 5.6 Skills fcf61c5, 5.7 Session Plugin Activation Gate 926ac71, 5.8 Session Context Controls 6dc830e, 5.9 Session Lock Verification 6e38804, 5.10 Session Skill Consumption 579f1e9) with differential parity 299/299 at corpus v48/304, 65 expectation records, pinned v32 oracle untouched, zero spawn paths; recorded in decisions 47–57 and the Wayfinder map.

## 6. Evolution and stabilization

Stage 6 — Evolution & Stabilization (lean vision, ADR 0036): bounded,
measured `/evolve` workflows (baseline → candidate → evaluation →
comparison → reject or propose) over Profiles, Context, Skills, Plugins, and
Host, evaluation corpora/baselines, Profile/Context optimization, Skill
creation/refinement, Plugin/Host improvement proposals, compatibility,
performance, packaging, and stable release criteria. Evolve requires
evaluation; it prefers configuration over Host complexity and may recommend
deletion.

Status: complete and **Verified** at `e2c3540` — four slices across decisions 58–59 (6.1 Evaluation Corpus a79f613, 6.2 Workflow 0ba256f, 6.3 Proposal ddb18a4, 6.4 Packaging e2c3540) with differential parity 315/315 at corpus v52/320, 81 expectation records, pinned v32 oracle untouched, zero spawn paths; recorded in decisions 58–59 and the Wayfinder map.

## 7. Godot externalization

Stage 7 — Godot externalization (lean vision, ADR 0036): the Godot domain and its host adapters move to the standalone siralos-godot repository, pinned in the monorepo as an external path dependency, keeping the core domain-neutral and adapters core-only.

Status: complete per decisions 60–65 — the plugin is fully self-contained; the last recorded clean external revision was `c8777b1bc5abc214e5092a489aef62ad1f0b9b41` (historical; see the §10 checkpoint caveat), and the old external path dependency was later removed (ADR 0037 option A). The plugin repository is managed independently.

## 8. Real Model/Provider

Real Model/Provider (lean vision, ADR 0036): declarative provider/model/credential/endpoint in ProfileRecord with both `env:NAME` and explicit literal `key:VALUE` credential forms, Host-mediated bounded HTTP adapters, an all-purpose generic provider with provider-neutral placeholder defaults, and determinism-port replay recording of provider responses.

Status: complete and **Verified** per decisions 66–71 — ProfileRecord fields + siralos.toml parsing (67 C1), HostCredential handling for environment and explicitly literal credentials (68), the registry with typed OpenAI/Anthropic adapters and the all-purpose GenericProvider, bounded 1 MiB sanitized HTTP adapters (2d6f5d9-era hardening), replay recording with typed Recorded/Unavailable availability and the recorded 68 §4 secret-hygiene sweep (70), the hermetic provider-generic subject at corpus v53/321 files (316/316 applicable required, 82 expectation records, pinned v32 oracle untouched), and the fresh full-gate run in the roll-up (71); zero spawn paths. The in-flight profile-approval repair additionally binds dangerous profile bytes to an exact trusted `profileApproval` digest and re-reads that approval on `/reload`; it is not recorded as completed until its final verification gate passes, so it does not alter the historical decision status above.

## 9. Release readiness (1.0)

Two things stood between this tree and a published release. The version question
was decided on 2026-12-15; the license remains open. Neither is a coding task
inside this repository.

- **The version stays `0.0.0` (owner decision, 2026-12-15).** Moving it to
  `1.0.0` would stop the external Godot plugin (`siralos-godot`) from resolving:
  that project declares `siralos-core = { path = …, version = "0.0.0" }`, and a
  caret requirement on `0.0.0` admits exactly `0.0.0`. The change — removing the
  `version` key from that path dependency — is prepared and verified locally, but
  the owner decided the workspace version stays where it is rather than
  coordinating a cross-repository bump.
- **No license has been published.** Until one is chosen, every artifact is
  "all rights reserved"; the release workflow therefore refuses to publish while
  no license file exists. The tag-triggered workflow has never executed and is
  not registered on `origin/main`. That is separate from the historical CI
  evidence recorded above: CI has run, while the release path has not.

What does exist today: the release workflow (tag-triggered, digest-bearing,
publication authority isolated from ordinary validation jobs), the clean-clone
smoke test it runs before publishing anything, the
[stability contract](docs/development/STABILITY.md) for the 1.x line, and the
[changelog](CHANGELOG.md).

The differential reference set is a frozen oracle of 239 records plus 118
candidate-authored expectation records for scenarios introduced after the freeze,
plus any record retired through the reviewed supersession list (one today,
`user-config-matrix`; the mechanism also exists for the version identity when
it moves).

## 10. The 1.0 alignment work — state, blockers, and what remains

An owner-commissioned alignment audit of this harness produced a work breakdown
that is being executed step by step. This section is the durable record; the
working ledger in `.plan/STATUS.md` is local, gitignored scaffolding, so anything a
later session needs must appear here or in a commit.

### Shipped

| Commits                                           | What landed                                                                                                                                                                                                                                                     |
| ------------------------------------------------- | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `60a56fa`                                         | Step 1 — the differential harness extracted into its own excluded workspace, so a bare `git clone` of the product builds                                                                                                                                        |
| `04cdcf0` `5f6a069` `fdf6cb3`                     | Step 2 — CI honesty: the clean-clone resolution guard, the annotation of the pinned plugin revision, and the profile-config scratch-path race that failed a gate run once in six                                                                                |
| `d7e1a82`                                         | Step 3 — the secret-hygiene gate scans git-ignored files; ADR 0036 §10 reconciled                                                                                                                                                                               |
| `c52ca9d`                                         | Step 4 — headless mode, `siralos --print <prompt> [--json] [--cwd <dir>]`                                                                                                                                                                                       |
| `a24695f`                                         | Step 5 — documentation truth: `scripts/check-doc-truth.mjs`, the retraction ledger, 20 obsolete Node-rationale sites replaced with the ported-parity reason and its corpus pins                                                                                 |
| `2c884d4`                                         | Workstream 1 — `ARCHITECTURE.md` archived (112,644 bytes, digest captured before the move) and rewritten for the live tree                                                                                                                                      |
| `eb95bc5` `b241c69`                               | Workstream 2 — `README.md` rewritten as a user-facing front door; rule 3 of `check:docs-truth` extended to refuse milestone status outside this file; the completed Stage-4 gate archived                                                                       |
| `e3d83fc` `0eaa83e`                               | W3.1a — digest-bound supersession list, with a self-digest, a per-entry disclosure in the audit, and eight adversarial lists refused with named codes                                                                                                           |
| `49a0be1`                                         | The last false claims the removed TypeScript tree left in `ENGINEERING.md` and `README.md`, plus two stale CI labels                                                                                                                                            |
| `9e5fb6b`                                         | W3.2 — `docs/development/STABILITY.md` and `CHANGELOG.md`; the release blockers recorded in §9                                                                                                                                                                  |
| `fa68d0a` `d6e5140`                               | W3.3b/W3.3a — the clean-clone release smoke test and the tag-triggered release workflow                                                                                                                                                                         |
| `cf3e7df` `5c4e654` `2df3c89` `6a44f93` `382f6fc` | Block C1 — the command table stops claiming to be the product's vocabulary; four inert `.reasonix` references dropped; the `sha2` product ratchet and the zero-scenario subject assertion; `docs/development/REACHABILITY.md` plus `npm run check:reachability` |
| `a649ae9`                                         | Block C2 (first slice) — one atomic staged replacement, `crates/siralos-adapters/src/atomic.rs`, behind all six production writers                                                                                                                              |

### Settled by decision

- **Durable conversation threads (owner decision 2026-12-17,
  [ADR 0047](docs/adr/0047-conversation-thread-persistence.md)).** The owner
  approved a bounded, private, unscoped thread store under
  `<state>/threads/v1/<workspace-fingerprint>/<authority-fingerprint>/` that
  persists exactly the provider-visible `SiralosApplication.history` plus
  thread id, timestamps, and opaque binding fingerprints. This is the bounded
  exception to the AGENTS.md no-persistence rule and clarifies SECURITY.md:
  the bounded model-visible `ToolExecutionResult` may persist while raw
  command output never does. Restore is conversation data only (fresh system
  prompt, tools, policy, empty approvals/grants, no checkpoints, no event
  replay, no automatic provider request, no tool re-execution). Saves use
  staged atomic digest CAS, refuse credential-shaped snapshots whole, and
  enforce 64 files / 64 MiB retention with current/claimed/unsupported/invalid
  files protected; corrupt known-schema files are quarantined and newer
  schemas are left in place. Claims are advisory (not an OS lock), live or
  unverifiable owners block resume, PID reuse conservatively blocks resume, and
  the stale-claim retry is once. `/new` clears history, pending one-time
  approvals, and the failure ledger while keeping permissions/provider/model/
  checkpoints and moves the active pointer. Scoped sessions,
  `/permissions`/`--permissions`, desktop, headless/`--print`, evaluation, the
  harness, and self-update health probes never read or save threads. Desktop
  and scoped threads, thread pickers, `/threads`, `/resume`, titles, search,
  delete, and export are deferred.

- **Terminal rebuild-and-restart (owner decision 2026-12-17/18).** The owner
  fixed the TUI self-rebuild semantics: `/self-rebuild` (TUI only, idle only)
  builds the running Siralos with the same build as `siralos self build`,
  activates the candidate with the same shared activation as
  `siralos self activate` (launcher journal compare-and-swap generation + 1),
  saves the conversation thread and releases its claim,
  closes the current session cleanly (terminal restored), and opens the new
  build in the same terminal with the original arguments and inherited stdio.
  A failed build (no activation attempt) or a refused activation prints the
  path-free typed failure, keeps the failure record for the next session's
  context segment, and opens the last generation - the binary that was already
  running. Conversation continuity is the existing unscoped thread auto-resume
  (ADR 0047); no scoped-session persistence change and no live switch. Desktop
  rebuild is deferred pending a redesign; the shared vocabulary stays
  compiled. `/rebuild` remains the module-declaration command.

- **Legacy rename-aside self-update retired (owner decision 2026-12-20).**
  Plain entries without a launcher installation journal are no longer
  activation or rollback targets: `siralos self activate` and
  `siralos self rollback` refuse them with
  `SELF_ACTIVATE_INSTALLATION_UNMANAGED` /
  `SELF_ROLLBACK_INSTALLATION_UNMANAGED` and a fixed, bounded, path-free
  instruction to migrate once via `siralos self install --entry <path>`. No
  rename-aside staging, swap, restore, or legacy installation-record
  read/write remains; old `installation-<key>.json` files are left untouched.
  One-time `self install --entry` migration, launcher-owned journal and
  content-addressed install/activate/rollback, automatic launcher rollback,
  and `/self-rebuild` on launcher-owned entries remain unchanged;
  `/self-rebuild` on an unmanaged entry refuses and reopens the running
  executable.

- **Declarative module application (owner-directed 2026-10-20,
  [ADR 0040](docs/adr/0040-declarative-module-application.md)).**
  `[modules.<id>]` is the sole desired-state table. The product applies it at
  session startup and on `/rebuild`; `/modules-add`, `/modules-enable`, and
  `/modules-activate` are removed. `digest` may be omitted and resolved from
  the manifest; per-module failures are isolated and a failed replacement
  retains the prior working state. ADR 0045 has since retired profiles: the
  `[profile]` table is refused whole, `profileApproval` is refused as an
  unknown trusted-configuration section, and `--profile-digest` is removed.
  The frozen core command catalog and differential corpus are untouched.

- **W5.3 — lock honesty: verify-only startup, explicit lock command.**
  Siralos verifies `siralos.lock` on the composition path and never writes one
  there; the module doc of
  `crates/siralos-adapters/src/lockfile.rs` records that. The explicit Windows
  `siralos lock` command is the one writer: it recomputes the current lock
  from the module records and declared builds it can see, then writes only the
  advisory `siralos.lock` through the existing atomic writer. Startup and
  `/rebuild` remain verify-only, and normal execution still never silently
  modifies `siralos.lock`. ADR 0045 has since removed the profile-era
  `siralos profile lock` spelling, the scoped effective profile, and the
  profile digest from lock schema v4.

- **One secret-redaction owner in `siralos-core`.** `crates/siralos-core/src/doctor.rs`
  now owns the six ordered passes — `redact_secrets`, the ASCII `\b` boundary, the
  JavaScript `\s` set, and the greedy-run backtracking the reference's regular
  expressions rely on — and `harness/src/executor/brief.rs` re-exports
  it, so the 290-line duplicate and its thirteen functions are gone. The divergence
  shapes the four-seat panel enumerated are fixed against the recovered reference
  (`packages/core/src/doctor/safe-report.ts` at `5da5cde`), and the durable corpus
  in `doctor.rs` records its rows with expectations produced by executing that
  reference in Node rather than by reading it. Differential parity held at 352/352
  with no corpus amendment and no pinned record changed, and `#[allow(dead_code)]`
  is now refused under `crates/` by `scripts/check-rust-architecture.mjs`.

- **One rule model, three predicates.** The provider-id, model-id and
  credential-env-name rules now live once, in
  `crates/siralos-core/src/composition.rs` as `is_provider_id` (`:86`),
  `is_model_id` (`:101`) and `is_credential_env_name` (`:122`); the profile
  validator, the write boundary, the TUI form and the credential adapter all call
  them. Every inline copy of those three rules was replaced: core's
  `validate_provider_field`, `validate_model_field` and `validate_credential_field`
  (both the `env:` branch and the bare legacy branch), `write_profile_config`'s
  provider and model predicates (`crates/siralos-cli/src/interactive.rs:2934`) and
  `validate_live_model_id` (`:3269`), the credential `env:` and bare-legacy checks
  at the write boundary (`:2956`, `:2989`), the CLI's
  `validate_credential_env_name_inline` (deleted), `HostCredential::from_env_ref`
  and the bare legacy branch
  (`crates/siralos-adapters/src/provider/credential.rs`), and the TUI's
  `validate_provider_name` and `validate_model_name`. The _messages_ stay separate
  per boundary by design, and the shared clause tests were adopted where core names
  one: the TUI carries a deliberate second register ("Human-readable error (D2) —
  validation rule unchanged"), so its `validate_endpoint_value` and
  `validate_model_display_name` keep their own texts and their own clause order
  while calling core's `has_http_scheme`
  (`crates/siralos-core/src/composition.rs:137`) and `is_printable` (`:146`) in
  place of clauses they used to test inline, and `write_profile_config` does the
  same for its endpoint guard (`crates/siralos-cli/src/interactive.rs:3050`) and its
  display-name guard (`:3026`). That endpoint guard is four sequential clauses with
  an early return each — one evaluation per clause, with the bound read from
  `MAX_PROFILE_ENDPOINT_BYTES` instead of a hardcoded `512` — where it used to wrap
  the same conditions in one outer test and re-evaluate them to choose a message.
  The TUI's `validate_api_protocol` was left on its own closed set at the time,
  refusing the two legacy protocol aliases `Protocol::parse` accepts — the third
  divergence, since closed (see [Settled by decision](#settled-by-decision)).
  Both write-guard message sets are pinned by
  `write_profile_config_endpoint_messages_are_pinned` and
  `write_profile_config_display_name_messages_are_pinned`.

- **W4.5 step one — the three provider clients are comparable, and the drifts it
  found are recorded rather than fixed.** The three identical client-build sites
  now share `provider::build_http_client`; a base-URL seam
  (`crates/siralos-adapters/src/provider/openai.rs:146`, `anthropic.rs:139`)
  lets an offline probe — a loopback fixture server in `provider/mod.rs` plus
  tests in each client's own test module — drive the real `call_*` paths with no
  live network: failure classification through the real path, the shared
  cancellation message, each client's own success event sequence, the request
  each client actually puts on the wire, and a `(status, body)` matrix over
  `{400, 401, 404, 429, 500, 503}` × {short, ~10 KB, HTML, ~10 KB HTML}. The
  probe records
  today's behaviour as a baseline, **not** approved parity. What it recorded and
  this round deliberately did not change:
  - **Error text shape.** The shared `run_chat_pipeline` builds the openai and
    anthropic HTTP-error text from a 512-character control-filtered snippet and
    embeds `reqwest`'s full status line (`openai error 400 Bad Request: ...`) at
    `provider/mod.rs:280`, while `generic.rs:832` builds
    `response failed: <code> at <url> - <body>`, cut at the first `<` to 240
    characters, and appends `RATE_LIMIT_HINT` on 429 only.
  - **No shared converter.** `openai.rs` and `anthropic.rs` never call
    `replay::completion_events_from_body`; only `generic.rs:530` and `:698` do.
  - **A response walk that stated an asymmetry — now one pass.** `anthropic.rs`
    used to walk `value["content"]` twice: the first block inline, then `skip(1)`
    over the rest, with the `tool_use` extraction written out in both arms. It is
    now a single pass over the array (`anthropic.rs:258`) that states the
    asymmetry at a named `index == 0` branch (`:269`), with the extraction written
    once (`tool_call_event`, `:311`). **The asymmetry itself is unchanged, because
    it is behaviour:** a `text` field carried on a `tool_use` block reaches the
    event stream only when that block is **first** — the first block is read for
    `text` before its type is considered, while a later `tool_use` block takes the
    tool-use branch and never falls through to the text arm. Text on ordinary
    blocks is collected wherever it sits, so "text is first-block-only" would be
    the wrong reading. Five probe cases pin it —
    `probe_records_first_block_text_before_its_tool_call`,
    `probe_records_the_tool_use_guard_dropping_only_the_push`,
    `probe_records_a_tool_call_with_no_input_key`,
    `probe_records_every_later_tool_use_block` and
    `probe_records_the_skip_first_boundary` — all five passing against the two-arm
    walk before the rewrite and against the single pass after it, unchanged; they
    join the round-4
    `probe_records_the_text_field_of_a_tool_use_block_only_when_it_is_first`.
  - **Auth follows the provider NAME, not the declared protocol.**
    `generic.rs:429` dispatches on `provider == "anthropic"`, so two requests
    that declare `AnthropicMessages` authenticate differently; recorded by the
    `probe_records_that_auth_follows_the_name_not_the_declared_protocol` test.
  - **Tool pairing is wire-different.** `openai.rs` round-trips
    `tool_calls`/`tool_call_id`; `anthropic.rs:188` and `:203` drop
    `AssistantToolCall` to an empty assistant message and flatten `ToolResult`
    into user text.
    A sixth reported drift **did not reproduce**: all three chat paths embed the
    same 512-character snippet in their parse-failure text — the shared pair at
    `provider/mod.rs:297`, the generic chat path at `generic.rs:513`. The
    genuinely different message is the models-listing probe at `generic.rs:784`,
    which carries no body text at all.
    The literals recorded here as out of scope have since been consolidated into
    constants in `provider/mod.rs`: `"2023-06-01"` at `:84`
    (`ANTHROPIC_VERSION`), `"no provider response observed yet"` at `:90`
    (`NO_PROVIDER_RESPONSE_OBSERVED`), and
    `"Host cancelled the turn before provider start"` at `:68`
    (`CANCELLED_BEFORE_PROVIDER_START`) — the last was not listed in this entry,
    because nothing here had flagged it — now owning all four of its sites,
    including `provider/replay.rs:253`. The first two literals survive only in
    test assertions; the third is referenced only through its constant.
    Step two then extracted the send-onward region the two chat clients shared —
    send, post-response cancellation, bounded read, non-success mapping and JSON
    parse — into `provider::run_chat_pipeline` (`provider/mod.rs:232`), leaving
    each caller its own request construction and its own parse. The two
    asymmetries recorded above (`safe`/`text` on the error path,
    `snippet`/`text` on the parse-failure path) were preserved exactly, and every
    probe assertion — including the recorded-outcome assertions that observe what
    `record_outcome` receives — passed unchanged before and after the extraction.
    `generic.rs` sits deliberately outside that extraction: it streams — its
    `CallOutcome::Streaming` becomes a lazy iterator over the response — and its chat
    path returns `CallOutcome`, while `run_chat_pipeline` buffers the response and
    returns `ChatPipelineOutcome`, so the shared pipeline does not fit its shape. The
    drifts recorded here are findings, not approved parity: repairing any of them
    changes observable behaviour and needs its own reviewed decision, exactly as the
    three validation divergences did before they were closed.

- **File-level redundancy: swept, and the honest answer is a negative.** All 999
  tracked files were hashed against each other: exactly one byte-identical group
  exists, the freeze-record pair recorded under "Owner decisions pending". There are
  no zero-byte files, no tracked build artifacts under any `target/`, no corpus file
  the manifest does not name (359 files under `tests/differential/corpus/`: the 357
  scenario files, every one of them resolving, plus `manifest.json` and its
  `README.md`), and no script that nothing references — all ten under `scripts/` are
  reached from `package.json`, a workflow, or a document. The one remaining
  candidate class is historical rather than duplicated: `docs/wayfinder/tickets/`
  holds 97 tickets, 52 of them sharing a filename with a decision that supersedes
  them, and `tests/differential/evidence/r11/EVIDENCE.md:58` links one ticket by
  path from digest-bound evidence — so deleting tickets is a history decision, and
  for the linked one a corpus amendment, never a cleanup.

- **One JavaScript string-order rule.** `crate::js_string::cmp` now owns the
  UTF-16 code-unit comparison that `language::diagnostic::utf16_cmp` and
  `projection::segments::js_string_cmp` each implemented — two copies of a rule
  whose subtle case (an astral scalar's lead surrogate sorts below a BMP scalar
  above U+E000) is silent when it is wrong. The module is a leaf: it takes no
  import from this crate, so it adds no edge between `language` and `projection`,
  which reach each other nowhere. Both copies are deleted and both call sites moved; the
  three contract tests moved with the rule, and the crate's test set is unchanged
  at 626 names, one of them renamed to drop the deleted function's name.
  Differential parity held at 352/352 with no corpus row moved. It is **not** an
  optimization: the largest segment set anywhere in the pinned corpus is three,
  so the second site's defect was never measurable, and the numbers recorded in
  `docs/development/performance-baseline.md` belong to the first site alone.

- **59 core functions were public to no one.** `RUST_STYLE` asks for the narrowest
  visibility that works, and a `pub fn` in a `pub mod` is nameable by path even when
  nothing names it. Every `pub fn` in `siralos-core` was checked against the
  identifiers that appear in the adapters, the CLI, the harness, `fuzz/` and the
  external plugin: 186 of them are named by no consumer. The compiler then settled
  what the names could not. 87 are re-exported with `pub use`, so they are the crate's
  deliberate surface and stay `pub`. 40 are unused by every library build and also
  stay `pub`, because withdrawing public API is the owner's decision and not a
  cleanup — 15 of those are named exactly once in the entire repository, at their own
  declaration, so nothing calls them at all. The remaining 59 are now `pub(crate)`.
  Verified by compiling every consumer — the workspace, `harness/`, and the external
  plugin with `--all-features` — with clippy across all targets reporting no
  never-used item, and differential parity holding at 352/352.

- **178 core constants were public to no one.** The same sweep, run over `pub const`
  rather than `pub fn`: 281 declarations, of which 52 are re-exported and 31 are named
  by a consumer, leaving 198. The compiler reported 20 of those unused by every library
  build, and they stay `pub` for the same reason the functions above do. The remaining
  178 are now `pub(crate)`. Verified by the same route — every consumer compiled, clippy
  across all targets clean, differential parity at 352/352 — and with the same caveat
  the whole exercise carries: it narrows a declared surface, it does not change
  behaviour.

- **Two core types could be narrowed; the other 83 teach the sweep's limits.** 652 type
  declarations: 456 are re-exported and 111 are named by a consumer, leaving 85. Only
  `ProposalValidationError` and `ResearchLimitSet` survived narrowing, and the compiler
  restored the rest — some of them for more than one reason:

  - 2 leak into a public interface (`TickView`, `VersionParseError`);
  - 17 have members no code reads — fields (`group`, `revision`, `reference_id`, `sha256`,
    `state`, `idempotent`, `classification`, `reason`), methods (`binding`,
    `requested_capabilities`, `provisional_grant`, `as_str`, `kind`, `is_empty`, `clear`,
    `has_evidence`), associated constants (`MAX_SELECTED`, `MAX_ID_BYTES`,
    `MAX_RULE_ID_BYTES`) and enum variants (`InvalidOperation`, and `Create`/`Edit`/
    `Delete`);
  - 21 are reached from `siralos-adapters` only when the `differential-harness` feature is
    on, which is how the harness builds it;
  - 26 are used by the harness itself, which lives outside the workspace, so only a build
    of `harness/` proves it. The harness holds values of those types without naming them;
  - 16 appear in the signature of a `pub` item, so narrowing the type narrows that
    signature; `cargo check` reports those as warnings and the gate's clippy, with
    warnings denied, is what makes them fail.

  Together those are the sweep's limits, and they are why this pass is recorded rather
  than quietly dropped: a check over names sees a `pub use`, but not a type reached by
  inference, nor one reached through a feature gate, nor one reached from the crate the
  workspace excludes, nor one that leaks through a public signature. The members are
  recorded rather than removed, and at least some are dead by decision: `Create`/`Edit`/
  `Delete` belong to the workspace mutation capability the fail-closed posture refuses to
  exercise, so deleting them would delete preparation, not redundancy.

- **2026-11-27 — the withheld surface was deleted on the owner's direction
  (commit `3c8a040`).** The three bullets above recorded what was kept because
  withdrawing public API is the owner's decision; that decision is now made. The
  deletion used the compiler rather than a name sweep: a scratch copy narrowed
  every public declaration in `siralos-core` to crate visibility, both
  workspaces were built, and anything that failed as a re-export or a consumer
  use was restored. 111 items were left uncalled and removed — 48 files, 60
  insertions, 1,739 deletions — covering methods and associated functions, free
  functions, constants, two structs whose every field was unread, and one enum
  variant. Eighteen tests that exercised only deleted items were removed with
  them and twenty-one were adapted; no `dead_code` suppression was added. Core
  tests fell from 567 to 549 as a direct consequence; the adapters, CLI and
  harness counts are unchanged. This supersedes the earlier counts (40
  functions, 20 constants, 20 members): the compiler also found items that share
  a name with live API (`parse`, `as_str`, `is_empty`, `new`), which name
  counting cannot see.

  Two follow-ups are recorded rather than silently dropped. Five calibration
  types in `projection/calibration.rs` are now constructed and read by nobody
  but were outside the member-level mandate; whole-type removal is a separate
  decision. And two re-exported types lost their only constructors
  (`SeededRandomSource`, `RuntimeArtifactRef`), so they remain exported but are
  no longer constructible in-tree.

  **2026-12-18 — the owner approved both follow-ups (slice S2).** The whole
  dead calibration module (`CalibrationSample`, `SegmentBytes`,
  `PerModelCalibration`, `PerSegmentFit`, `CalibrationReport`) and the two
  re-exported types (`SeededRandomSource`, `RuntimeArtifactRef`) were deleted
  with their declarations and re-exports. The only remaining constructors of
  `SeededRandomSource` were its four own unit tests, which were removed with
  the type; no product caller existed. The same owner decision requires
  `siralos self install` to take an explicit `--entry <path>` (the omitted
  flag previously defaulted to the running executable, which the install path
  always refuses) and retires the test-only
  `self_activate::initialize_launcher_installation` helper, its
  `LauncherInstallSuccess` result type, and `SELF_ACTIVATE_INIT_INVALID`;
  its callers now use the real `install_launcher` path.

- **The fuzz crate has never been built successfully, and two of its three targets were broken.**
  `fuzz/` is excluded from the workspace and needs nightly, so ordinary gates do not
  build it. All six recorded scheduled assurance attempts failed; the latest failed at
  `Build fuzz targets` rather than proving any target. `cli_args` called
  `OsString::from(String::from_utf8_lossy(..))` in its `#[cfg(not(unix))]` branch, which
  does not type-check — and a Linux runner never compiles that branch, so CI would not have
  caught it either. `corpus_scenario` imports `siralos_cli::harness::Scenario`, and
  `harness` has not been a module of `siralos-cli` since the differential harness became
  its own excluded workspace (ADR 0033). The first is fixed: a plain `cargo check` of the
  fuzz manifest now builds `version_parse` and `cli_args`. The second is `corpus_scenario`
  under "Owner decisions pending".

- **The fuzz crate's lock file is stale too, and `--locked` refuses to build it.** It
  records 53 packages where the manifest graph now resolves about 420, because the crate
  depends on `siralos-cli` and the CLI gained the adapter and runtime trees since the lock
  was written. `cargo check --manifest-path fuzz/Cargo.toml --locked` stops with "cannot
  update the lock file ... because `--locked` was passed to prevent this". Refreshing it
  writes 3,475 lines and 369 package entries, which is not a change this session should
  make blind: a nightly toolchain is not installed here, so no fuzz build can confirm the
  resolution, and the crate is unbuildable for the reason above anyway. The refresh belongs
  in the same reviewed change that resolves `corpus_scenario`.

- **One of the three validation divergences this section recorded as reproduced
  and unrepaired was closed in the 2026-10-04 hardening pass, and the record was
  not corrected until 2026-11-27.** Commit `3705d3f` (_centralize redaction,
  protected paths and profile integrity_) repaired the adapter `key:` branch the
  same day, so no owner decision is outstanding for it; the other two divergences
  stayed under Remaining until they were fixed on 2026-11-27 (below). The
  record-path claim recorded beside them was a separate finding, closed in the
  same pass by `3705d3f` and `de6f668`; it was never one of the three.
  - **The adapter's `key:` branch is no longer laxer than core's.**
    `HostCredential::from_credential_str`
    (`crates/siralos-adapters/src/provider/credential.rs:29`) now refuses an empty
    value, a value over `MAX_PROFILE_CREDENTIAL_KEY_BYTES` (4096) and a value
    containing NUL — the same three refusals `validate_credential_field`
    (`crates/siralos-core/src/composition.rs:627`) applies. The boundaries still
    differ in message text, deliberately, and in clause order only for an input
    that cannot occur: the adapter is reached from an applied profile, which has
    already passed `ProfileRecord::validate`.
  - **A workspace record path can no longer drive rendering.** `validate_record`
    (`crates/siralos-adapters/src/module/manifest.rs:974`) and
    `validate_declaration` (`:944`) refuse any path carrying a control character
    (commit `3705d3f`), and the modules view
    (`crates/siralos-cli/src/output.rs`) renders both the id and the path
    through `safe_module_label`, which replaces a control-bearing label
    with `[REDACTED]` (commit `de6f668`). The rest of the original finding still
    holds: ESC is swallowed and `\r` is caret-escaped, the path is never resolved
    against the filesystem — it is hashed into the lock as a string
    (`crates/siralos-core/src/composition/lock.rs:139`) — and `siralos.toml` is
    workspace-local (`.gitignore:43`).

- **W5.2 — `/cost` is implemented (commit `fa2c054`).** The command reports
  this session's provider-reported token totals — input, output, cached — as
  exact integers, and prints `not reported` for a dimension the provider never
  reported rather than a fabricated zero (`0` prints only for a real zero).
  The closing line states `tokens, not currency`, because the product carries
  no pricing table. `/cost` is one entry in the product command vocabulary,
  which now has 24 entries; the frozen core catalog and differential corpus
  are untouched. The same commit repaired the stdio turn accounting, so the
  stdio frontend harvests provider-reported usage like the TUI.

- **The three validation divergences are closed (2026-11-27).** Each was
  recorded under Remaining as open — the first two reproduced, the third
  reachable by construction but unproven — and waiting on an owner decision.
  All three are now fixed, each with its own commit and tests.
  - **Credential ordering (commit `ae3b672`).** `validate_credential_field`
    (`crates/siralos-core/src/composition.rs:636`) applies the `env:` name
    rule before the whole-value byte bound, so an `env:` name of 67 or more
    characters reports the name-shape message
    `A credential env name must match [A-Z0-9_]{1,64} after "env:".` on the
    load and write paths alike, instead of the derived
    `The credential exceeds the 70-byte bound.` on one path and the name rule
    on the other. Both texts are byte-identical to before, and a compile-time
    assertion records that the name bound implies the whole-value bound.
  - **Protocol aliases (commit `8c21061`).** `Protocol::parse` remains the one
    closed set. The write boundary (`write_profile_config`, and the TUI form's
    `validate_api_protocol`) now accepts the legacy aliases
    `openai-compatible` and `anthropic` and stores the canonical spelling; the
    staged-output verification compares canonical to canonical, so a value the
    loader reads back can no longer be one the writer refuses to store. The
    loader is unchanged, so existing configurations keep applying.
  - **Declaration-id rendering (commit `9cd007b`).** A rejected declaration's
    raw table key is escaped before it reaches `/modules` or `/rebuild`, so a
    quoted newline in a `[modules.<id>]` key cannot forge a line; the refused
    id is still named, and C1 controls are neutralized at the terminal
    boundary. Both render sites are covered by tests.

- **Redundancy removals and required `self install --entry` (owner-approved
  2026-12-18, slice S2).** The dead `projection/calibration.rs` module (five
  types) and the two re-exported never-constructed types `SeededRandomSource`
  and `RuntimeArtifactRef` are deleted; the 2026-11-27 follow-up text above is
  updated, not erased. `siralos self install` now requires `--entry <path>`:
  omitting it is a path-free usage error at argument parsing, and the dead
  running-executable default is removed. The test-only
  `self_activate::initialize_launcher_installation` helper,
  `LauncherInstallSuccess`, and `SELF_ACTIVATE_INIT_INVALID` are retired; its
  test callers now use the real `install_launcher` path.

### Remaining

1. **The default-tools campaign (ADR 0038) lands in phases; `write`/`edit`, undo, and `bash` enforcement are wired.** `read`/`write`/`edit` are registered default tools
   behind their gates (containment, protected paths, atomic writers,
   auto-checkpoint, per-action approval), each backed by its adversarial
   suite — the substitution-gate repair (requested-name stability plus
   commit-time parent identity, ADR 0038 §10) and the live interactive
   approval prompt are in. Checkpoint undo is a user operation (`/undo`,
   `/undo <id>`, `/undo --last`) restoring `write`/`edit` preimages
   byte-exactly behind an explicit confirmation (corpus v87, thirteen
   `undo` subjects). `bash` runs the exact approved invocation on every
   platform under the permission-only backend (ADR 0043, decision 183):
   the approval binds the command bytes, the resolved shell and argv, the
   working directory, the resolved environment and the limits into one
   digest; the post-grant recheck refuses if any of them changed; the
   supervisor kills the child when either stream passes its cap; and every
   decision is audited under the trusted state directory. No filesystem,
   network or process-tree isolation is claimed for an approved command,
   and the unapproved direct path still refuses with a typed
   `sandbox_unavailable`. The pinned Sandbox Runtime, its probe and canary,
   its CI provisioning and the `sandbox.backend` configuration key were
   deleted in corpus v97; the Phase 2b offline wasm proof is withdrawn with
   a dated record. The runner
   mapping is pinned by four `bash-executes` corpus subjects (stub
   backend, v88, `platforms: ["*"]` because the stub runner is
   host-injected and platform-independent); real-spawn coverage —
   stdout and stderr cap kills, timeout and cancel kill, stdin EOF, the
   exact bound environment, the approved working directory, and one audit
   record per decision — runs as ordinary tests on this host, so an unrun
   check is still never a green pass. What stays closed: file deletion (D5,
   no delete tool), private run directories, Git inspection, and
   Godot surfaces. Corpus v88 (350 scenarios) pins the new behavior
   with candidate-authored `default-tools`, `ui-components`, and `undo` expectation records and a
   printed audit; no frozen record was edited.

### Blocked

- **The version identity (§9)** — decided 2026-12-15: the workspace stays
  `0.0.0`. The prepared patch is not applied.
- **Publishing anything** — the license is now Apache-2.0 (`LICENSE`,
  2026-12-15), so the release workflow's license gate is satisfied. Nothing is
  published: the branch has not been pushed, and the owner decided on 2026-12-15
  to leave external validation and publishing unpursued for now.

### Owner decisions pending

- **The two visibility findings are resolved: the surface was deleted**
  (owner-directed 2026-11-27, commit `3c8a040`). The sweep they came from records
  what was kept and why, the compiler-driven deletion of 111 uncalled items, and
  the two follow-ups — five calibration types now dead as whole types, and two
  re-exported types that lost their only constructors. Both follow-ups were
  approved by the owner on 2026-12-18 and removed in slice S2.
- **A regression budget for the measured workloads.**
  `docs/development/performance-baseline.md` defines budgets for version parsing only, and
  says enforceable gates need a stable same-machine history that does not exist yet. The
  two measured optimizations — the secret-redaction byte scan and the diagnostic sort —
  have before/after columns and no budget, so a regression in either would not be caught by
  anything today. **Decided 2026-12-15: the numbers stay informational; no
  enforced budget is added.**
- **The hardlink-target refusal in `atomic.rs`.** **Decided 2026-12-15: allow
  the replacement.** A target with more than one hard link is not refused; the
  replaced name gets the new contents and the other names keep the old contents,
  which is what rename-based editors do. The behaviour is stated in SECURITY.md;
  no check was added.
- **W2.5's AGENTS.md roll-call.** The plan recorded a "seat roll-call" to be moved
  into `docs/development/PROJECT_CONTEXT.md`; it exists in neither that file nor
  `AGENTS.md` today, and the 32k-character line it was meant to fix is absent
  (longest line 1,246). **Dropped by owner decision 2026-12-15.**
- **External validation of the exact current revision.** A push is required before the
  canonical workflows can produce evidence, but a push alone does not change an
  unverified status into a pass. **Decided 2026-12-15: not pursued for now; the
  branch stays local until the owner pushes.**
- **The O3/I3 credential teaching message.** `crates/siralos-cli/src/tui.rs` carried
  a second credential-env-name validator whose failure text taught the pattern
  instead of restating the rule — verbatim: `this looks like the key itself -
Siralos stores the NAME of the environment variable holding your key; create it
with setx YOUR_API_KEY_NAME "the-key" and enter YOUR_API_KEY_NAME here`. It could
  not reach a user: every caller was inside that file's `#[cfg(test)] mod tests`,
  and the provider-add form's `ApiKey` handler
  (`crates/siralos-cli/src/tui.rs:3510`) stores a non-`env:` value verbatim as
  `key:<value>` with no validation at all, so nothing displayed it. It was deleted
  in the round-3 consolidation, and the surviving production message is the terse
  `A credential env name must match [A-Z0-9_]{1,64} after "env:".`. **Decided
  2026-12-15: the provider-add form accepts the actual key.** A literal value is
  stored as `key:VALUE`; an environment-variable name stays optional. The field
  description now says so instead of implying an environment variable is
  required, and no validating or teaching branch was added. The README's
  recommendation to prefer `env:NAME` remains advice, not a requirement.
- **The `corpus_scenario` fuzz target — RESOLVED (owner-directed rewire,
  2026-10-10).** The fuzz crate depends on the harness workspace
  (`fuzz/Cargo.toml`), and the target calls the harness's own strict
  scenario gate — typed JSON parse, strict shape validation, canonical
  digest, with no filesystem and no process — instead of importing a
  module the CLI no longer owns. The assurance job builds the fuzz targets
  with no sibling checkout (the harness no longer depends on the external
  module), and `fuzz/Cargo.lock` was refreshed in the
  same change. The strictness under test is unchanged: unknown fields,
  unknown subjects, and bad parity classifications stay typed rejections,
  covered in-repo by the harness's adversarial tests plus two
  entry-point tests.
- **The modules reconsolidation — RESOLVED (owner-directed, 2026-10-10,
  [ADR 0037](docs/adr/0037-module-composition-and-godot-decoupling.md)).**
  The domain/plugin vocabulary is one noun (Module) across code, CLI
  (`/modules-*`), manifests (`[modules.<id>]`, `module-manifest.toml`),
  and docs; wire identifiers (`siralos:domain-abi@1.0.0`), differential
  subject names, and the `godot-*` execution surface stay frozen by the
  pinned oracle. This also closes W1.6b (the Plugin/Domain terminology
  rename). Corpus v83 carries the amendment: two supersessions (the CLI
  vocabulary records) plus re-pinned expectations, with the audit
  printing all three superseded records. The `siralos-godot` removal the
  directive asked for is RESOLVED by option A, executed 2026-10-10: the
  digest-bound retired-subjects mechanism (`retirements.json`, sibling of
  the supersession list with its own adversarial guards) retires the 34
  pinned `godot-*` records, the 43 scenario files are deleted, the harness
  godot runners and the `siralos-godot` path dependency are gone, and CI
  provisions no plugin checkout — which also resolves the AGENTS.md
  `1bf2ca3` vs CI `c8777b1…` pin mismatch by removing both pins. Corpus
  v84 carries the removal (314 scenarios); the 9 post-freeze
  `godot-runtime-*` expectation records left with their scenarios, listed
  in the removal commit. Frozen residue stays by design: the `godot`
  config keys, the wire identity, the byte-identical oracle bundle, and
  the fail-closed `/godot` CLI vocabulary (ADR 0037 §7, resolved).
- **The duplicated freeze record — RESOLVED (owner-directed 2026-10-10).** The tracked
  freeze-evidence `candidate.json` was
  byte-identical to its sibling `oracle.json` (both `sha256 9f5f786…`) and is now
  DELETED as an approved pinned-record amendment. The two provenance roles survive
  as the recorded digests: `FREEZE.json:5-6` still records
  `referenceRecordsSha256` and `candidateRecordsSha256` as that same
  digest, and the evidence loader (`tests/differential/shared/evidence.mjs`)
  now confirms BOTH fields by hashing the retained `oracle.json`
  alone — exactly the verification the duplicate used to
  provide. [PROJECT_CONTEXT.md](docs/development/PROJECT_CONTEXT.md) §2 lists
  the four retained artifacts and
  `CHANGELOG.md` records the amendment; the parity claim itself is unchanged and
  lives in the digests plus the frozen `audit.json`.

### Deliberately not in 1.0

- **W4.2 option C** — deleting the 51-entry core command table and re-recording
  `cli-session-set` against the real CLI vocabulary. It is a corpus amendment with
  its own gate; the coverage guard added in C1 now makes it safe to attempt.
- Windows junction and case-variant tests for `atomic.rs`; the differential runner
  swallowing its build stderr.

### Post-1.0 by the plan

Governed workspace **mutation** — letting the model create or edit files at all —
is 2.0, semver-major, with live approvals and the replacement of the eighteen
`unavailable` corpus scenarios, each a reviewed oracle amendment. Until then the
model-facing surface is exactly three read-only tools and the closed effects stay
closed.

### Verification state

The current working tree is green for the complete local gate as of this
update. `npm run check` passes end to end in this working tree: format, lint,
documentation links, documentation truth, project context, identity,
public hygiene, secret hygiene, the Rust architecture check, the reachability
ratchet, the Rust format/clippy/test gates (siralos-core 541 library tests,
siralos-adapters 542 library tests plus 28 domain-conformance tests,
siralos-cli 531 library tests, differential harness 95: 1,737 passed,
4 ignored, 0 failed; the Phase 8 move transferred 47 tests from core to the
harness, the earlier v93 retirement removed 20 runtime_ops tests, the v95
context retirement removed 196 passing and 1 ignored harness tests, and the
Phase 2a/6 slice adds two adapter regressions for the bounded async error body
and its read cap, and strengthens its stream-cancellation regression), and
`npm run check:differential` with **parity held on 304/304 applicable required
scenarios** (4 explicit platform skips, 1 accepted informational deviation).

**Prebuilt-outline portability (Windows, 2026-11-23).** Two fresh workspaces
carried byte-identical portable inputs — the 889,818-byte component (SHA-256
`6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce`), manifest
(`868263c42249ab1a290c81eadf33aac15bccb7f3ffde03839dc294a6fcd2618a`),
declaration (`e32b178b5c03d9abe5ff4a875230209d0ca1cbc1eb547415eacd8c09cb2a20fc`),
and existing-format `siralos.lock` (file
`3dbad601b244e9e12a6c4882cb4836e0fa9810640c818bdb6ef90b4b6f2416a9`; lock digest
`421afc9332912d398d7d0a63d8853666514939456630d0ba28f9d0c323a13814`, profile
digest `4b5bdef96976b4a5a361e2db2aed3b9004451fbd8603cbf6c44e0df92b9bc023`).
Run through the real `siralos --permissions` TUI with the local scripted
provider, both matching-approval runs exposed the same 6-tool schema including
`rust_outline`, returned the same `src/session.rs` outline result, and
`/modules` reported `Modules active (session): rust-outline (digest 6b8953f6,
path plugins/rust-outline)` with `lock: current (advisory)`. Removing only
`moduleApproval` from the second run left every portable file and the lock
byte-identical, dropped `rust_outline` from the 5-tool schema, and `/modules`
reported `read-scope session: no modules are loaded`. The generic declarative
path rejects the reserved outline ABI after manifest resolution and before
activation (startup and `/rebuild`); the scoped session retains the resolved
`ModuleRecord` for the display and lock check. Linux verification remains
deferred; controlled source builds and lock-format migration remain separate
milestones.

**Phase 5 acceptance (Windows, 2026-11-23).** Removed the unreachable scoped
`/modules` arguments and branch from stdio; the TUI worker report remains the
scoped display path. ADR 0040 now distinguishes the ordinary declaration view
from the scoped active-module report. The Phase 0 `note.txt` workload was
reused on the current `--stdio` path with the local scripted provider: the
normal turn (selected `baseline` skill) carried `Selected skills: baseline`
metadata and no body at 5,221 → 5,656 request bytes, while the explicit
`/skill baseline Read note.txt and return its exact text.` turn carried the
same metadata plus the 44-byte body with its digest and delimiters at
5,462 → 5,897 bytes (a 241-byte first-round delta). Both completed one `read`
round and returned `needle in hay` in the tool result and final answer. Phase 0
recorded 6,373 → 6,808 bytes for its selected-skill variant and had no
explicit-body run. These are observed single-run request sizes, not a
controlled benchmark: they establish what the wire carried, not an efficiency
or quality claim. Confirmed differences prevent a byte-level comparison: the
Phase 0 baseline registered seven tools (`workspace_list`, `workspace_read`,
`workspace_search`, `read`, `write`, `edit`, `bash`), while the current surface
advertises six (`workspace_read` was removed in Phase 1); the provider/model
names differ; the system guidance differs (1,645 bytes current); the current
request includes keys the Phase 0 record does not describe
(`prompt_cache_key`, `stream_options`), so the framing cannot be compared; and
the current tool schema is 3,325 bytes. The observed first request was 1,152
bytes smaller, which is not attributable to a controlled change.

In a scoped `--permissions` session, two reads of `note.txt` with an on-disk
edit between them left the newest tool result carrying
`BETA-MARKER changed content` and SHA-256
`c547dea6dc527e32189533fc664e953f8c24a7cf11494e7f1c39e296c41b9c76`, while the
earlier result carried the initial alpha content. Reopening `/permissions` and
denying `note.txt` produced `Read permissions applied: 1 item(s) denied;
fresh Read-only conversation (Edit and commands off)`. The fresh request
contained only system and user roles, carried neither the alpha/beta content
nor the `c1`/`c2` tool results, and the next read was refused with
`Path is denied by the Host read policy.` The scoped schema was the five
read-only tools (no write/edit/bash).

Bounded history and oversized requests reuse the recorded four
47,000-byte-read evidence in this ledger: 195,110 → 100,086 request bytes with
`read-3`/`read-4` retained and eight earlier items dropped at 24,771 estimated
tokens, and an oversized active turn blocked with the hard-limit message while
the following small turn completed. No gap was demonstrated in that evidence,
so this slice did not change the context path. **Unmet:** explicit bounded
compaction (a derived summary replacing older turns) remains unimplemented, so
failed or cancelled compaction cannot be exercised yet. Paired-history
retention, permission filtering, stale-source re-reads, denial, and the fresh
conversation after `/permissions` all passed. Linux verification remains
deferred.

**Phase 8 extraction (Windows, 2026-11-23).** The live-caller search came
first: outside the four modules themselves, the only references to
`runtime::{visual,interaction,qa,profiling}` were the harness composition
subjects and each module's own tests; no `crates/` product caller exists, so
all four moved. They lived under the harness `runtime_ops` module directory
(since retired below) using a private harness module pattern
(`#![allow(dead_code)]`, `pub(crate)` modules, direct submodule imports). `harness/src/harness/subjects/composition.rs`
imported the moved contracts from there while they existed and keeps the core
types that still have live consumers: `RuntimeBudgetInput`,
`create_runtime_budget`, `RuntimeMode`, `RuntimeError`, and the
execution/identity types. Core removed
the four files (2,042 lines including their module-owned tests), their module
declarations, and their root re-exports; `runtime::test_support` was removed
because its only consumer moved. The typed `unavailable` outcomes, evidence
digests, and live runtime behavior are unchanged.

This is a move, not a deletion: 2,042 implementation and test lines left
`crates/siralos-core` as four file renames (visual 521, interaction 526, qa
500, profiling 495), and the same implementations were added under `harness/`
with a 35-line `runtime_ops/mod.rs` owner wrapper. Core's `runtime/mod.rs`
lost 60 lines of module declarations and root re-exports and gained a 5-line
move note; the harness composition imports were retargeted (20 additions, 16
deletions) and `harness.rs` gained one module line. No test, typed refusal, or
replay behavior was deleted. Repository-wide deletions outside this move:
**0**. The replay corpus, frozen
v32 oracle, and post-freeze expectations are byte-identical to `d2f0200`
(`git diff --quiet d2f0200 -- tests/differential` exited 0; manifest SHA-256
`7417aaff8997fdf2f75d665d3deeb150eddf2f018ddd5829f1409ccd703b0e94`, oracle
`9f5f7861903b626da53d958f40d51d341edd3e31790acfe05e72768373d398eb`,
expectations
`18d6beb4a1f44654cc0c0bf7abe9983757c103be9088f9dcbfb0d8bfbb371474`).
Reachability was refreshed with `node scripts/check-reachability.mjs --write`
and formatted: 65 unreferenced product modules of 210 (was 69 of 214); the
four moved modules left the product catalogue.

Windows results before the retirement below: `npm run check` passes end to
end (siralos-core 588, down
from 608 by the 20 moved tests; siralos-harness 264, up from 244 by the same
20; siralos-adapters 539 with 2 ignored; siralos-cli 524 with 1 ignored;
domain-conformance 28; 1,943 passed, 6 ignored, 0 failed) and
`npm run check:differential` holds **351/351 applicable required** parity with
4 explicit platform skips and 1 accepted informational deviation. Linux
verification remains deferred.

**Phase 8 retirement (Windows, 2026-11-23).** Retired exactly four replay-only
subjects — `visual-evidence`, `run-interaction`, `qa-workflow`, and
`run-profile` — under ADR 0037 §7's post-freeze-only removal precedent. Each
had four scenarios and four candidate-authored expectation records and zero
frozen oracle records; no live product route or surviving subject used their
implementations, and the live runtime, readiness, and doctor contracts are
untouched. Removed 16 scenarios (corpus v92/356 → v93/340), 16 expectation
records (151 → 135; every surviving record value is unchanged), the matching
manifest entries, harness record builders, validation and dispatch arms, and
the `runtime_ops` module directory including its 20 module tests. The corpus
manifest was regenerated (`corpusSha256`
`f4da34bda82f6f26fdb142202c827e5afd99832df27cdc8b3522a90ecd0e3160`), both
`CORPUS_VERSION`/loader stamps moved to 93, the strict-loader assertion remains
340, and the 384-scenario capacity that the retirement reduced to 340 was
restored by the follow-up review. The post-freeze
retirements/supersessions documents were re-stamped to v93 and then to v94
with the knowledge retirement (retirements entries hash
`ccd9f42488d0136f9f86b849b3a3d18748083075ae70b2a1902e4b4b118866d5`;
supersessions entries hash
`a4769c6f4a90ea49f6387b707dcefe4a14e4f9c7386f536f113adab4d816635c`).

This is a retirement of coverage, not a silent deletion: **3,086 lines of
code** were deleted by the retirement commit (runtime_ops 2,077 —
interaction 526, visual 521, qa 500, profiling 495, wrapper 35; record builders
458; protocol validators 259; scenario-input validation 234; records dispatch
20; contract lines 14 — 12 subject-list lines plus 2 replaced version/capacity
lines; harness dispatch 8; loader lists 8; harness version/cap/module constants
7; the strict-loader count assertion 1), alongside the 16 scenario files and 16
expectation records. The retirement commit also added six lines (composition
+1, harness.rs +2, tests.rs +1, and the two replacement contract lines),
leaving a net code deletion of **3,080**; the follow-up capacity restoration is
a net-zero replacement. The
pinned v32 oracle bundle remains byte-identical, and the reachability report
was refreshed by its generator (65 unreferenced product modules of 210; the
four moved/removed modules left the product catalogue in the prior extraction,
and this retirement added no product modules).

Windows retirement results: `npm run check:differential` reports **335/335
applicable required scenarios**, four explicit platform skips, and one
accepted informational deviation; the full gate is **1,923 passed, 6 ignored,
0 failed**, with siralos-core 588 and siralos-harness 244 (the 20 runtime_ops
tests are gone). Linux verification remains deferred.

**Phase 8 task-cluster extraction (Windows, 2026-11-23).** The caller inventory
came first. No product crate imports `siralos_core::{task,planning,executor}`;
the in-repo consumers are the differential harness (`harness_r134`, the
`task-contract` and runtime-record subjects) and
`harness/benches/task_baseline.rs`. The standalone `siralos-godot` repository
was scanned at the former Godot CI pin
`c8777b1bc5abc214e5092a489aef62ad1f0b9b41`, checked out from the public
repository into a disposable worktree. That is a recorded historical scan, not
a verified current downstream revision; at that pin it imports only
`siralos_core::{identity,workspace,language,runtime,tool}` and nothing from the
cluster, so the recorded downstream check cleared. Moved the 22-file cluster
(14,152 lines: task 6,062, planning 3,308, executor 4,782) and its 154-line
benchmark into `harness/src/task`, `harness/src/planning`, and `harness/src/executor` and
`harness/benches/task_baseline.rs`. The harness consumes it as `crate::task`,
`crate::planning`, and `crate::executor`; the benchmark uses
`siralos_harness::task`. Core keeps the shared identity and approval code
(`identity`, `identifier`, `doctor`, `security`); the moved contract uses the
existing public `compute_artifact_digest_hex`, the raw `artifact_digest_hex`
helper stays `pub(crate)`, and only `is_element_id` is newly re-exported. The
task-specific identity schema constant moved with the cluster. The harness
keeps the intended development-dependency versions (criterion 0.7.0,
proptest 1.11.0). The v95 context retirement applies only the five package
changes from `70222cc` (clap and clap_builder 4.6.6, walkdir 2.5.0, zerocopy
and zerocopy-derive 0.8.56) while retaining the current windows-sys
selections; the exact combination passes offline locked metadata for
x86_64-pc-windows-gnu. The benchmark command is now
`cargo bench --manifest-path harness/Cargo.toml --locked --bench task_baseline`.

This is a move, not a deletion: the 22 files and the benchmark left
`siralos-core` as renames, and no cluster test or replay behavior was
removed. Core tests moved from 588 to 541 and harness tests from 244 to 291
(the same 47 tests), keeping the full gate at **1,923 passed, 6 ignored, 0
failed**; differential parity remains **335/335**, four platform skips, one
informational deviation. Reachability was refreshed by its generator: **56
unreferenced product modules of 190**. The corpus, expectations, and frozen
v32 oracle bytes are unchanged. The review follow-up restored the
384-scenario capacity in `MAX_SCENARIOS` and `CONTRACT_LIMITS.scenarios`
while keeping the strict-loader assertion at 340 and the corpus at v93, and
corrected the core runtime comment about the retired subjects. Linux
verification remains deferred.

**Phase 8 Windows checkpoint (2026-11-24).** Comparing Phase 0 source
`07ee812` with the final Phase 8 commit `70222cc`: product Rust went from
152,555 to 139,804 lines (250 to 212 files; net −12,751); developer-harness
Rust went from 32,093 to 59,397 (25 to 71 files; net +27,304);
repository-wide tracked Rust/JavaScript changed by +22,217/−7,380 (net
+14,837 across 147 files). Moved code is not deleted code: 14,306 lines (the
22-file cluster plus the 154-line benchmark) moved from product to harness,
and the earlier runtime_ops retirement is reported separately at 3,086 gross /
3,080 net deletions. The Phase 0 `note.txt` fixture ran at both revisions
under the same 1.97.1 toolchain (`x86_64-pc-windows-gnu`), provider
`phase0-loopback`, model `echo`, `openai-completions`, profile name
`phase0-compare`, selected `baseline` skill, and scripted provider: `07ee812`
sent 6,373 → 6,808 bytes with seven tools including `workspace_read` and the
selected skill body embedded; `70222cc` sent 5,212 → 5,647 bytes with six
tools (no `workspace_read`) and metadata only (`Selected skills: baseline`),
while an explicit `/skill` turn carries the body; both returned `needle in
hay`. The measured executables were the `dev`-profile
`cargo build --locked --bin siralos` binaries: `07ee812` at 524,988,337 bytes,
SHA-256 `95533ce37a762996c0d6c061c77ef41bb262bc8d7563ddb88371ec69ab267aed`;
`70222cc` at 548,837,009 bytes, SHA-256
`a27d7655c99f670f79454bc518c97903087f6917e16f38e0055ffc4c8f967cd5`. The
measured root `Cargo.lock` SHA-256 values are `07ee812`
`8af2aeab49b362637b8e62ec9f95efc5762cda871adcccdd2a28f34ad275ca88` and
`70222cc` `eea54573618a017b682cad5c4201223b3d7cbdbfcf3a23273f65ecb4806af2cd`.
The behavior difference is confirmed, and the observed size difference is not a
controlled benchmark. The next deletion candidate was the core knowledge
module (1,325 lines, no product importer); it is retired in the next paragraph. Linux verification remains deferred.

**Knowledge-revisions retirement (Windows, 2026-11-24).** `knowledge.rs` had
no live product caller: `crates/siralos-core/src/lib.rs` declared it, the
adapters and CLI imported none of it, and its only executor was the
`knowledge-revisions` differential runner. The v93 gate ran before the
deletion and held **335/335 applicable required** (four platform skips, one
informational); the last candidate records for `knowledge-seeding` and
`knowledge-revisions-state` hashed to
`198ba5ab6df16c8f356c6f3560dc947f2332ee4251ce5169d1337eb73f6e2b34` and
`2d9d3234fc4c0a47d4ffe994bc879c48f104a2ac5dab0a33dc99993681421f2a`, matching
their frozen v32 records. Both scenario IDs are now digest-bound retirements
(ADR 0037 §7 option A) in
`tests/differential/evidence/post-freeze/retirements.json`; the frozen bundle
is byte-identical and its knowledge record parser remains in
`tests/differential/shared/protocol/records.mjs` and
`tests/differential/shared/protocol/r13-authority.mjs`. Removed
**1,657 Rust lines** (`knowledge.rs` 1,325, its `lib.rs` export 1, the
knowledge-only runner/validation in `subjects/r13_authority.rs` 310, the
dispatch arm 12, the subject constant and corpus-version line 2, the loader
arms 6, and the strict-loader assertion 1), plus the two scenario files (45
lines) and the JavaScript knowledge-only input validation and subject
declarations (25 lines); the module had no unit tests, and six lines were added
in the same edits (net −1,651 Rust lines). The separate `research.rs` comment
rewrite is a net-zero 1/1 and is excluded from that count. Coverage retired: two of 340 scenarios (335 to 333
applicable required), ten fixture cases, and the `knowledge-revisions`
subject; the live context, instruction, research, reference, and doctor paths
stay. The corpus advanced v93/340 to v94/338, the loader capacity stays 384,
the strict assertion is 338, retirements/supersessions and their negative
fixtures are re-stamped to 94, and the manifest and reachability catalogue
were refreshed (55 unreferenced product modules of 189; manifest
`corpusSha256` `50d6897b0eff7ab93e026baabf671e42c8971799d675de203bd9f1e2595f50c6`).
The audit prints 36
retired records; both new IDs are present. The full gate remains **1,923
passed, 6 ignored, 0 failed** (core 541, harness 291), with differential
**333/333**, four platform skips, and one accepted informational deviation.
Linux verification remains deferred.

**Context-family retirement (Windows, 2026-11-24).** The v94 baseline held
**333/333 applicable required** with 29 post-freeze expectation records and
zero frozen records for the seven archived context subjects (`context-graph`,
`context-representation`, `context-scheduler`, `context-tool`, `context-scan`,
`context-benchmark`, `context-session`). Under the post-freeze removal
precedent, those 29 scenarios and 29 candidate expectations were removed
without retirement entries; the frozen bundle stays byte-identical. Removed
**20,480 code lines and added 24** across the archived family and its
exclusive support (net −20,456): `context_benchmark.rs` 6,923, the
`legacy_context` modules 10,562, the seven runners/validators in
`subjects/context_session.rs` 1,781, the JS validators and subject
declarations 1,066, and the remaining dispatch/loader/module wiring 148;
the 29 scenario files remove 560 JSON lines. Coverage retired: 29 required
scenarios (333→304), 29 of 135 expectation records (106 remain), and 196
passing plus 1 ignored harness tests (291/2→95/1; the deleted files declare
199 `#[test]` functions). `tui_render_record` now renders its ring from the
fixture's existing `now`/`events` fields without the archived scheduler
types; the 4 `tui-render`, 11 `context-projection`, and 4 `context-controls`
records were compared byte-for-byte with v94 and are unchanged. The corpus
advanced v94/338 to v95/309; the loader capacity stays 384; the strict
assertion is 309; retirements/supersessions and negative fixtures are
re-stamped to 95 (36 retirements, 6 supersessions; entries
`0b567f7d985264c2ee025d4a44b0093ceea83b9bfc901f895bb8a8c310ce2620` and
`b89dd1c64832d09ec4406e14c261c47ce5b2ac0e55e7b13c337cc5a97801c262`); manifest
`corpusSha256` `f82a50c3d6ffc60c52e7d65830b766edbb76b2cb002e6ad4e0d306e5512e5030`;
reachability remains 55 of 189. The full gate is **1,727 passed, 5 ignored,
0 failed** (core 541, harness 95), with differential **304/304**, four
platform skips, and one accepted informational deviation. Linux verification
remains deferred.

The differential gate is no longer blocked. `harness/Cargo.lock` was stale
against the product lock (it predated the adapters' `libc` target dependency),
so `--locked` refused to build the harness and every differential result was
unreproducible. The lock now carries that one dependency entry; at that time no other version
changed, and the harness builds and runs. The v95 context retirement then
applied the five package changes from `70222cc` (clap and clap_builder 4.6.6,
walkdir 2.5.0, zerocopy and zerocopy-derive 0.8.56) while keeping the current
windows-sys selections; the exact combination passes offline locked metadata
for x86_64-pc-windows-gnu, and criterion 0.7.0 and proptest 1.11.0 stay
aligned with the root lock.

Six scenarios changed behavior during the security and lifecycle repair, each
deliberately, and the evidence records say so rather than hiding it:

- `tests/differential/evidence/post-freeze/supersessions.json` carries ONE
  digest-bound supersession retiring the frozen `user-config-matrix` oracle
  record: the frozen record echoed a rejected local-directory path value, and
  diagnostics no longer echo configured paths.
- `tests/differential/evidence/post-freeze/expectations.json` has five records
  refreshed to the same rule: `provider-generic` (status-only transport error
  text, no request URL), `composition-effective.invalid-ignored` (no rejected
  field name), and the three `context-session` scenarios (the workspace profile
  `siralos.toml` was protected from the model-visible context graph, so the
  working set was one node smaller than the frozen record). The `context-session`
  subject was later retired with the archived context family.

Seventeen expectation records and two reference records changed vocabulary
during the modules reconsolidation ([ADR 0037](docs/adr/0037-module-composition-and-godot-decoupling.md)),
each deliberately, with the evidence saying so: sixteen `composition-lock`,
`composition-plugin-selection`, and `composition-plugin-activation` records
plus one `evolve-proposal` record re-pinned in place (render strings and
digest domains now speak modules), and two supersessions retiring the frozen
`command-catalog-snapshot` and `cli-session-set` records (the `/domains-*`
vocabulary is now `/modules-*`). The pre-existing `user-config-matrix`
supersession was re-stamped for the v83 bump with its replacement record
byte-identical.

Corpus v84 then retired the `godot-*` surface through the new
digest-bound mechanism: 34 retirements printed in the audit with reason,
decision, and both digests; 43 scenario files deleted; 9 post-freeze
`godot-runtime-*` expectation records removed with their scenarios; the
harness godot runners, the `siralos-godot` path dependency, and the CI
plugin provisioning deleted. The frozen oracle bundle is byte-identical;
only the execution set shrank, by digest-bound owner decision.

The in-flight alignment work is still not complete: the repair design
(`docs/superpowers/specs/2026-09-23-security-and-lifecycle-repair-design.md`,
committed with the security and lifecycle repair) remains in
progress, and no owner-visible release or external run exists.

Local results are evidence for the machine and exact working tree that ran
them. The current in-flight revision has no external run, and the latest
recorded remote-main Rust and assurance runs failed as recorded above. The
release workflow has never executed and no release exists.

Earlier differential observations remain historical context, not a current
result: two environment-level failures (`candidate TIMED_OUT for
godot-runtime-launch.cancelled` and a Windows Job runner exit before proving its
managed range empty) occurred while the same code passed before and after.
Decision 17 records the sibling spawn-timeout flake. No external run covers the
current in-flight tree, so this observation neither corroborates nor
contradicts it.

**2026-11-27 — the declared-build slice, full gate with one environment caveat.**
The repository gate ran end to end with the file sandbox lifted and `TEMP`/`TMP`
redirected to a session-writable directory; without that redirect the
differential runner's scratch directory lands in the machine temp, which the
Windows ACL profile denies to the spawned harness, and the first candidate
scenario fails to write its record. Format, lint, documentation links,
documentation truth, project context, identity, public hygiene, secret hygiene,
Rust architecture, reachability and the differential audit all pass. The
differential reports **parity held: 309/309 applicable required scenarios, 4
explicit platform skips, 1 accepted informational deviation**, with the six
superseded and 36 retired records printed as before.

The Rust test step reports 579 passed, 2 failed, 3 ignored. The two failures are
`workspace::handle_mutation` renaming and hard-linking through
`NtSetInformationFile`, which return `STATUS_ACCESS_DENIED` inside this
harness's process tree even with the file sandbox lifted. The file and its
helpers are byte-identical to `d0f459b`, a raw hard-link creation in the same
session temp succeeds, and the earlier owner-recorded unsandboxed Windows gate
passed these rows, so they are a limitation of this process tree rather than a
branch regression; they remain unverified here. The harness suite reports 95
passed and 1 ignored.

**2026-11-28 — the permission-only retirement, full gate with the same
environment caveat.** The gate ran end to end with the file sandbox lifted and
`TEMP`/`TMP` redirected as above. Corpus **v97**: 314 scenarios, 39 retired
records, 3 supersessions (the `context-projection` amendments). Documentation
links, documentation truth, project context, identity, public hygiene, secret
hygiene, Rust architecture, reachability, clippy and format all pass. The
differential reports **parity held: 309/309 applicable required scenarios, 4
explicit platform skips, 1 accepted informational deviation**; the supersession
and retirement guards each refuse all eight adversarial lists with their named
codes. The Rust test step reports 615 passed, 2 failed, 3 ignored — the same two
`workspace::handle_mutation` rows, reproduced at the previous gate and untouched
by this work. The harness suite reports 95 passed and 1 ignored.

**2026-11-28, second gate (the typed failure view and lock schema v3).** The
gate ran again at the same corpus v97: prettier, lint, documentation links,
documentation truth, project context, identity, public hygiene, secret hygiene,
Rust architecture, reachability, clippy and format all pass, and the differential
re-ran to **parity held: 309/309 applicable required scenarios, 4 explicit
platform skips, 1 accepted informational deviation**. The Rust test step reports
**629 passed, 2 failed, 3 ignored** — the same two `workspace::handle_mutation`
rows. Its first attempt stopped at prettier on the newly added ADR 0044, which is
why the formatter step is named here rather than assumed.

**2026-11-30, third gate (profiles removed, lock v4, the recovery chain).** The
gate ran end to end on a clean target at corpus v102: prettier, lint,
documentation links, documentation truth, project context, identity, public
hygiene, secret hygiene, Rust architecture, reachability and the supersession and
retirement guards all pass, and the differential reports **parity held: 297/297
applicable required scenarios, 4 explicit platform skips, 1 accepted
informational deviation**. The Rust test step reports **695 passed, 2 failed, 7
ignored** — the same two `workspace::handle_mutation` rows. Two stops on the way
were mine, not the code's: public hygiene refused a home-directory example in a
new test, and the reachability ratchet refused two new modules missing from the
report. Both are fixed, and they are named here rather than only the green
re-run.

**2026-11-30, final-HEAD note (Keep and the installation proof).** The aggregate
gate could not be re-run after `015b193` and `8486a9d`: the escalated approval
prompt went unanswered at 120 s, 300 s and 600 s, so `npm run check` never
started. The suites were run individually at `569a6d3` instead - adapters 722
passed with the two known `handle_mutation` rows, CLI 656, core 633,
conformance 28, harness 94 - and clippy with warnings denied, formatting and the
reachability ratchet are clean. That is not the aggregate gate, and it is
recorded as a gap rather than a pass. The installation proof also needs a temp
area with several gigabytes: on a constrained temp it fails mid-release-build
with `failed to write`, which is an environment limit, not a proof failure.

**2026-12-14, fourth gate (scoped Edit on Windows).** The gate ran end to end
at `5e007ad`: documentation links and truth, project context, identity, public
and secret hygiene, Rust architecture, reachability and both evidence guards all
pass, and the differential holds parity at **297/297 applicable required
scenarios, 4 platform skips, 1 accepted informational deviation**. The Rust test
step reports **763 passed, 2 failed, 8 ignored** - the same two
`workspace::handle_mutation` rows that fail on this host independently of the
change, which is also why that step exits 101.

**2026-12-14, note after the self-build handoff.** At `381bd8f` the Rust
suites and the sandboxable gates pass - formatting, lint, architecture,
reachability, identity, project context, secret hygiene and documentation links -
with the same two known `handle_mutation` rows failing. The aggregate gate could
not be re-run: the escalated approval prompt timed out. Documentation truth,
public hygiene and the differential therefore remain verified at `5e007ad`, the
last HEAD where the full gate ran, and not at the current one.

**2026-12-14, history audit.** The history was rewritten so the personal home
name used in the self-build fixtures never exists in reachable history: the fix
is folded into the commit that introduced it (`e16fd8f`), the two later docs
commits were replayed (`381bd8f`, `0c47827`), and the single citation of a
replayed commit was updated. A full-history audit over 16,623 blobs then found
no remaining personal identifier. What remains is the project's public GitHub
handle in repository URLs, a generic `reviewer` home placeholder in sandbox
tests that predates this work and was accepted as noise, generic CI runner paths
in recorded evidence, synthetic test tokens, and reserved example domains. No
credential, real email, or host path was found.

**2026-12-15, fifth gate (self activate and rollback).** The gate ran end to end
at `2c06b39`: documentation links and truth, project context, identity, public
and secret hygiene, Rust architecture, reachability and both evidence guards all
pass, and the differential holds **297/297 applicable required scenarios, 4
platform skips, 1 accepted informational deviation**. The Rust test step reports
**798 passed, 2 failed, 8 ignored** - the same two `handle_mutation` rows. The
run also caught a real bug: an environment value of `run` was treated as
unambiguous by the self-build failure sanitizer and rewrote the generated run
id; three-character values now replace only standalone tokens and a regression
row injects `run`. Two earlier attempts failed for environmental reasons rather
than code: the differential harness could not write under a temp root its token
could not access, and the first fixed run then exposed the sanitizer bug.

Direct replay corroborates the runner: the harness binary was invoked once per
scenario with the runner's own arguments (`run --corpus … --root … --out …
--scenario <id>`) and every record compared canonically against its pinned
oracle, its supersession replacement, or its candidate-authored expectation. 313
of 314 current scenarios are byte-identical; the single difference is
`state-dir.unset.windows`, whose scenario declares `parity: informational` and
whose `stateDirSha256` hashes this machine's state path. No required scenario
deviated.

## 11. Harness overhaul

### Realigned delivery order

The existing Siralos Host is the minimal baseline for both the TUI and the
desktop. It runs one bounded model and tool loop, dispatches tool requests
through one Host authority boundary, and keeps calls and results paired in
bounded conversation state. The Host validates arguments and checks permission
before an effect. Each client shows the same run and decisions.

The first desktop milestone uses built-in Views. The first editable system
prompt is one optional personal Markdown file used by every session.
This delivery order was adopted on 2026-11-25. The original phase numbers
locate work and evidence.

1. **Minimal Host and personal prompt** (Phases 0, 1, and 5). Keep the
   verified loop as the starting point. Read `~/.siralos/prompt.md` beside
   the trusted user configuration when a new session starts. Include it as
   editable guidance alongside the built-in instructions for the available
   tools. With no file, use the built-in guidance. The context inspector
   shows the effective prompt and where it came from. A text editor is
   enough for the first version. Desktop settings can edit the same file.
   Verify a captured provider request before and after a prompt edit and
   exercise an allowed read, a denied read, and the bounded stop through
   the existing Host. Keep the Phase 5 continuity evidence for the separate
   question of carrying task decisions across trimmed turns.
2. **Built-in Windows desktop** (Phase 6). Connect chat, one built-in
   failure View, the Read explorer, and outside-file approval to the shared
   Host. Keep one machine layout and show data from the open project and
   run. Verify two projects can use the same layout with different
   live data. Move or resize a built-in panel and verify the layout
   survives reopening. Built-in Views can ship on the verified Read path
   while Linux verification is deferred.
3. **Scoped Edit and controlled builds** (Phases 2a and 2b). Prove the Windows
   scoped mutation effect before enabling Edit. Resume the selected live
   Linux build proof when that verification is available. Host file
   permissions govern Host tools. Commands require a prepared, digest-bound
   approval; there is no enforcing backend and no confinement claim behind it
   (ADR 0043). The owner parked
   production Windows scoped Edit at the recorded Windows full gate (1,773
   total Rust tests passed, 4 ignored, 304/304 applicable differential) and moved
   independent package and known-good module recovery evidence forward in
   parallel. The test-only native, checkpoint, and Host proof remains recorded
   below. Product scoped Edit shipped on Windows on 2026-12-14; the Host path
   grant, exact approval integration and production cleanup approval are
   complete, and Phase 2 remains open for the real frontend, the release gate
   and Linux.

   **Scoped Edit preparation (2026-12-02).** The per-path grant and the
   prepared-edit action now exist and are verified: `PathGrant` is root-`Deny`
   with exact-file allows sharing the read policy's evaluator, precedence and
   folding without ever being consulted by it; preparation requires both
   grants, refuses protected and excluded paths before any open, holds the
   original no-follow with read and delete rights but share-read only, derives
   the name, file identity and bounded preimage from that handle, requires the
   old text to occur exactly once, and binds path, identity, before and after
   digests, operation and scope in a domain-tagged length-prefixed digest.
   `recheck` re-derives the leaf through the retained parent, and the hold dies
   on every refusal and on drop; Windows enforces that exclusivity.
   None of it is registered or constructible from the CLI, and `execute`
   refuses with a typed code, so no file can change and no checkpoint is
   created.

   **Install and registration (2026-12-14).** The owner approved the narrow
   cleanup under ADR 0041, and the route now ships on Windows. `execute` stages
   beside the target, preflights hard-link support before any checkpoint, writes
   the checkpoint from the held preimage before displacement, quarantines the
   original, links the staged bytes into place exclusively, verifies identity
   and bytes, marks the checkpoint applied, and dispositions only its own two
   temporary handles so both names vanish; a cleanup failure reports that the
   edit landed and the names remain rather than claiming failure. The session
   scope carries an exact-file edit grant, the permissions picker has an Edit
   column with the hard Edit-implies-Read invariant, the scoped composition
   registers the edit tool only for a non-empty grant with its checkpoint
   store, and the guidance and notice say that edits are limited to the granted
   files and always require approval. The approval path is verified end to end:
   one resolver request, deny or cancel changes nothing and creates no
   checkpoint, approve edits exactly the granted file with no temporary names
   and one applied checkpoint carrying the preimage, and a legacy edit approval
   can authorize neither the prepared action nor the reverse. Still open: the
   Linux half, the real frontend, the release gate, and recovery beyond the
   documented manual procedure.

4. **Reproducible packages and composition** (Phases 3 and 4). Use the Rust
   outline module to prove one controlled build from pinned source, toolchain,
   and dependencies. Compare output digests and reconstruct the composition
   in two roots. Extend the lock once it can bind those inputs and outputs,
   the selected Host and Profile, stable shared guidance, and the declared
   desktop layout, renderer, and modules. Personal guidance and approvals
   remain local to each machine. Lock schema v4 (ADR 0044) binds the selected
   Host version, the renderer, the declared layout bytes and the built-in
   guidance digest alongside modules and builds; v1 to v3 stay readable and
   migrate on rewrite, the personal prompt is deliberately not bound so two
   machines' locks stay comparable, and v4 no longer carries a profile digest
   because profiles are gone (ADR 0045). The
   producing half shipped: `npm run proof:outline-build` builds the outline
   module twice from two isolated roots - four pinned input digests, the
   toolchain pinned by release, commit and host, 36 vendored crates per root
   with equal canonical manifests, offline builds and a path remap - and both
   roots produce 888,410 bytes with sha256 `bb0e9c62…`, equal to the digest
   recorded on 2026-11-26. The composition half shipped too: each root stages the
   artifact, its measured declared build and a private home, `siralos lock` writes
   a v4 lock in each, and the two locks are byte-identical (1,122 bytes, sha256
   `ce999a1d…`) with `modules[0].digest == builds[0].output.digest ==
bb0e9c62…`. A flipped input byte refuses with `BUILD_INPUT_DRIFT` and leaves
   the lock byte-unchanged, and reverting restores the same lock. Both halves of
   this item are now proven with measured evidence; it closes.
5. **Generated Views and module recovery** (Phases 6 and 7). Prove that the
   known-good artifact can run from its stored inputs before trying an
   update. The first manual restore criterion is proved in the 2026-11-26
   module recovery note below, and the chain now runs as product verbs.
   `recovery stage` copies the declared crate source no-follow and restores the
   known-good bytes - component `6b8953f6…` and manifest `868263c4…` reproduce
   exactly, while the pre-profile declaration and pre-v4 lock are reported as
   provenance, not expectations. `recovery verify` runs that artifact from its
   stored inputs and reproduces output digest `434931d3…`. `recovery build`
   runs the declared `cargo-vendored/1` recipe, offline and supervised, and
   reproduces 888,410 bytes with sha256 `bb0e9c62…` - the same value the
   independent Node proof produces. `recovery attempt` runs verify, build, test
   and launch as a supervised child, appends one ledger record per completed
   step outside the build directory, refuses identical evidence without
   spending budget, and stops at a fourth attempt. A real attempt passes all
   four steps; a broken candidate fails at build with
   `CANDIDATE_DECLARED_INPUT_MISMATCH` and renders test and launch as
   `unknown`. The generated report is the explorer's third step and the
   acceptance artifact.
   `recovery keep` installs the exact verified artifact atomically: it re-hashes
   the artifact against both the attempt plan and the workspace declaration,
   stages every replacement before the first commit, commits component, manifest
   and record with compare-and-swap, rewrites the lock and restores every target
   byte-identically on any handled failure. A process killed between two commits
   is not rolled back, because there is no cross-file journal; that limit is
   disclosed in the code rather than implied by the test.

   **Detached recovery attempt (2026-12-16).** `siralos recovery attempt --stage
   <dir> --detach` validates the stage, new-evidence and attempt rules, writes
   the plan, claims a schema-v2 pending marker carrying an explicit owner PID,
   spawns itself as `--child --plan`, prints one bounded path-free run-id line
   naming `siralos recovery report --stage <dir>`, and returns; the child runs
   the same four steps with no parent supervision. Liveness is owner-first: a
   starting owner's marker is pending regardless of age, a running owner's
   marker is stale only when the owner is gone, and a starting owner that is
   verifiably gone waits out the ten-second startup grace. The child enforces
   the 30-minute total deadline itself across all four steps (verify and launch
   included), kills its step tree on timeout or cap, and records the typed
   failure and report; the foreground parent and the detached child clear a
   marker only when no child can still exist. Unix `kill -0` liveness and the
   Windows `tasklist` fallback are conservative and documented, and a single
   stalled verify/launch phase is bounded at the phase boundary.

   **Read-only recovery preview (2026-12-16).** `siralos recovery preview --stage
   <dir> [--json]` shows a staged attempt without writing, installing or running
   anything: the attempt count, the latest attempt (passed, failed, incomplete or
   absent), the candidate-side staged-manifest digest and the built artifact
   digest both labeled, the generated report body labeled with the attempt it
   describes (the report keeps describing the first failed attempt), and Keep
   eligibility. Eligibility is the exact Keep pre-write check set, moved into a
   shared read-only `probe_keep` that `recovery keep` still calls before its own
   commit re-verification, so preview and keep cannot drift; a stage Keep would
   refuse is still a successful preview carrying the typed refusal code. Digests
   come only from observed bytes, never from a recorded plan or ledger digest
   when the bytes cannot be observed, and output is path-free. Tests cover every
   refusal, no-write snapshots of stage and workspace bytes and mtimes, a later
   passing attempt against a first-failure report body, and human/JSON labels.

   **Recovery preview desktop view (2026-12-17).** On Windows, the desktop app
   (Read scope) has a "Recovery Preview..." button that opens the read-only
   preview: the user types a stage directory and Preview renders the attempt
   count, latest attempt result, both labeled digests, the ledger-generated
   report body labeled with its attempt, generated report-file presence and
   Keep eligibility, using the same shared `preview_keep` probe and rendering
   as the CLI. The view has no install action and writes nothing. It travels
   over its own `RecoveryPreview` worker command and event, not the generic
   report events; there is no TUI slash command and no stage picker. Tests cover
   the worker round-trip, desktop state, shared stage-path parsing, report-file
   presence and stale-report rejection. Profile generations are dropped with the
   profile feature (ADR 0045).

6. **Installation recovery and final verification** (Phase 8 — closed 2026-12-18).
   The product-path installation-update proof below closes the item. Activation
   health-checks the candidate before any journal commit; there is no
   startup-readiness handshake and no launch-time health probe. A
   launcher-owned installation rolls back automatically only when the
   journal's current image fails launcher validation or the OS cannot
   spawn/exec the validated image
   ([ADR 0046](docs/adr/0046-automatic-launcher-rollback.md)), committing one
   journal compare-and-swap and consuming the rollback slot; a non-zero child
   exit never rolls back, and an interrupted launch leaves either the complete
   old or the complete new journal. An explicit `self rollback` restores and
   health-checks the recorded rollback image after a runtime failure.
   Conversation continuity is the ADR 0047 unscoped thread: an ordinary
   unscoped TUI/`--stdio` session auto-resumes across the close/open, while
   scoped sessions and the scoped `/permissions` picker, the desktop app,
   headless `--print`, evaluation, the harness, and self-update health probes
   never read or save threads. The TUI `/self-rebuild` uses `self build`'s
   build path and the shared activation, saves and releases the thread, closes
   the terminal cleanly, and opens the new build in the same terminal with the
   original arguments; a failed build or refused activation prints the
   path-free message and opens the last generation (the running executable;
   a refused activation leaves the journal untouched and no legacy rollback
   file is consulted), and desktop rebuild stays deferred. Run the
   integrated acceptance checks before retiring superseded paths.

   **Product-path installation-update proof (Windows, 2026-12-18, HEAD
   8e7e3c7).** `npm run proof:installation-update` was rewritten from the
   superseded 2026-11-30 harness-swap script to the real product path and ran
   green: 100 PASS lines, 0 FAIL, exit 0, 515.3 s. It
   built `siralos` and `siralos-launcher` from this tree into a fresh temp
   debug-profile target directory (debug info and incremental off; 119.0 s,
   1.65 GiB), then removed that cache; only copies under the temp root and an
   isolated home were used. A copied plain `siralos.exe` was migrated with real
   `self install --entry <copy>` (the running-entry refusal is checked too)
   to the launcher entry, content-addressed image and generation-1 journal;
   health through the launcher entry (`--version`, `--help`, one
   `--print hello --json` turn) ran the installed image, and the whole copied
   tree was entry-for-entry byte-invariant across the check (the harness
   pre-creates the empty `.siralos/checkpoints` directory the product creates on
   a first session, proven by a separate state-control run, so the snapshot
   measures the health path rather than first-run initialization). A real
   `self build --stage` produced the receipt-bearing release candidate
   (189.1 s), and real `self activate --stage` through the launcher
   advanced the journal by exactly 1 with current = candidate and
   rollback = old current while an old-image `--stdio` process stayed alive;
   the entry bytes never changed, and a launch with the old image moved
   aside selected the new image. Real `self rollback` restored and
   health-checked the old image; after re-activation, a corrupt current image
   made the launcher auto-rollback with one CAS (generation + 1, current =
   old, rollback = null), the exact path-free stderr notice, clean JSON
   stdout and the restored image running. A truncated candidate was refused
   with `SELF_ACTIVATE_DIGEST_MISMATCH` before any journal or tree change; a
   non-zero child exit did not roll back. An unscoped `--stdio` thread saved
   a turn, survived activation, auto-resumed in a new process after the
   update (`You: hello`) and grew to four items; headless `--print` left the
   thread tree byte-identical. Install entry-write failure/retry, kill-point,
   thread-exclusion and `/self-rebuild` tests are cited by source presence only
   and are run by
   the repository gate, not by this proof. The output names product-protocol
   steps and harness decisions separately. The old 2026-11-30 harness-swap
   proof is superseded: its rename-aside then rename-in activation was a
   harness decision, not the product path, and its no-journal limitation no
   longer describes the product.

   **Self build and failure handoff (2026-12-14).** `siralos self build` builds
   the next binary into a stage with its own target directory, records the
   first failing step, the typed code and a bounded sanitized tail on failure,
   and leaves the running binary and the workspace byte-unchanged; a successful
   candidate is hashed and health-checked but never activated. A failed build
   leaves a durable record under the state directory, and the next session's
   context carries one bounded segment naming the failure with the sanitized
   tail, marked as untrusted build output, so Siralos can read the error, edit
   the source and rebuild; a successful build clears it and
   `siralos self failure --clear` dismisses it. A failed build also writes
   `<state>/self/last-failure.log` beside the record: the summary and the raw
   compiler tail, kept as emitted for the person reading the file; the terminal
   prints its path only when stderr is a terminal, and a successful build or a
   clear removes both.

   **Activation and rollback (2026-12-14).** With the hold lifted,
   `siralos self activate` and `siralos self rollback` ship on Windows.
   Measured on this host: rename-over of a running image is refused, deleting
   the image moved aside is refused until it exits, and moving it back by
   rename works. Activation therefore stages the candidate beside the
   installation, moves the running image aside to a run-tied rollback name, and
   moves the candidate into the absent path - never over. Before any rename the
   candidate receipt, re-hash and health check run; after it the installed path
   is health-checked even when the digest disagrees, and a failure restores the
   previous image and verifies it before saying so. `self rollback` verifies the
   recorded rollback image, restores it by the same move discipline and
   health-checks the result. A per-installation record keyed by the canonical
   installation path is written before the first rename and updated at every
   step, and every update is checked. This legacy rename-aside path was later
   retired by the owner decision of 2026-12-20; only launcher-owned journal
   activation and rollback remain.

   **Launcher-based self-update (2026-12-16).** The owner chose a stable
   launcher as the answer to the activation crash window, reversing the earlier
   shelving. Each launcher-owned installation lives under
   `<state>/self/installations/<key>/` (key = SHA-256 of the canonical entry
   path) with content-addressed images at `images/<sha256><EXE_SUFFIX>` and one
   strict bounded schema-v1 `journal.json` (4096 bytes, no path fields) holding
   the generation, `current` and `rollback` slots (digest, byte length,
   version, run id). The installed entry is the `siralos-launcher` binary: it
   reads its own canonical path, validates the current image (regular non-link
   file, byte length, SHA-256), spawns it forwarding arguments, environment,
   stdio, working directory and exit status, falls back to the rollback image
   when the current image does not validate, refuses path-free and spawns
   nothing when neither validates, never rolls back because a child exits
   non-zero, and on Windows passes `CREATE_NO_WINDOW` only when none of the
   standard handles is a terminal. Activation publishes the health-checked
   candidate image exclusively, health-checks it at its final image path, then
   commits generation+1 with `current=candidate` and `rollback=old current` in
   one journal write; rollback verifies and health-checks the recorded rollback
   image and commits it back; there is no pending phase. The launcher itself
   handles an explicit `self rollback` (verify, health check, journal write), so
   recovery does not need the current image to start. `siralos self install`
   requires `--entry <path>` and takes an optional `--stage <dir>`; it is the
   one-time installation or migration: it refuses to overwrite the running
   entry, installs the launcher (hard link or streamed copy), publishes the
   initial image and generation-1 journal, and completes an interrupted
   install idempotently. **Decided 2026-12-18: `--entry` is required** — the
   old running-executable default could never succeed and is gone; omitting
   the flag is a path-free usage error at argument parsing. Activation and
   install garbage-collect images the journal no longer references, skipping images
   that are running on Windows and retrying later, and report delete failures
   truthfully. Legacy plain-binary entries used to keep the earlier
   rename-aside swap and record until migrated once; the owner retired that
   path on 2026-12-20, so unmanaged entries are now refused typed with the
   migration instruction and old record files are left untouched.
   Journal commits use the existing atomic check-then-rename compare-and-swap
   under a process-local mutex: thread races are closed and tested, but two
   processes activating the same installation at once are not serialized (an OS
   lock would need a new dependency or unsafe at MSRV 1.85); that residual is
   disclosed rather than claimed. **Decided 2026-12-16: the owner accepted this
   documented residual; no OS lock is added.**

   **Automatic launcher rollback (2026-12-17, ADR 0046).** The owner accepted
   a narrow automatic rollback for launcher-owned installations, replacing the
   earlier 2026-12-16 "never auto-rollback" acceptance. It triggers only when
   the current image cannot be launched at all: launcher validation fails
   (missing, non-regular/link, wrong length, wrong SHA-256; one transient
   read/open retry, never on a digest/byte mismatch), or the OS cannot
   spawn/exec the validated current image after one immediate transient retry.
   On trigger the launcher re-reads the journal and proceeds only while the
   failed image is still the recorded current at the observed generation and
   slot identity (never undoing a newer concurrent activation or rollback),
   validates and health-checks the recorded rollback image at its
   content-addressed path with the existing isolated workspace/home and
   version check, commits exactly one journal compare-and-swap (generation + 1,
   current = rollback, rollback = null), writes a path-free notice to stderr
   (never stdout), and spawns the restored image with the original arguments,
   environment, stdio, and cwd. A non-zero child exit never rolls back, there
   is no launch-time health probe or startup-readiness handshake, failures are
   typed path-free refusals with fixed details, a CAS conflict is not retried
   against a changed journal, a write failure spawns nothing, and the consumed
   rollback slot prevents a loop. Explicit `self rollback` shares the one
   rollback operation with unchanged behavior and output; unmanaged plain
   entries are refused typed with the migration instruction (owner decision
   2026-12-20); journal
   schema stays 1 and the no-OS-lock cross-process CAS residual stands.

   **Durable conversation threads (2026-12-17, ADR 0047).** The owner approved
   the first bounded thread slice for ordinary unscoped TUI/stdio sessions. A
   schema-1 thread file (max 8 MiB, duplicate/unknown fields and variants
   rejected) stores exactly the provider-visible `ConversationItem` history
   (including omitted tool-call input) plus thread id, timestamps, workspace /
   authority / provider-route fingerprints, and nothing else. The authority
   fingerprint binds scope shape, capability rules, Read policy root/rules, and
   the edit grant; the provider-route fingerprint binds provider id and
   effective endpoint and excludes the model. Load validates the core 256-item
   / 1 MiB limits and transcript pairing, claims the active thread with an
   atomic `create_new` claim, and seeds history; fresh prompts run with rebuilt
   system/tools/policy and empty approvals. Saves happen once per settled turn
   in both the TUI worker and stdio loop, use staged atomic digest CAS (or
   commit-if-absent for a new thread), scan for credential shapes and refuse
   the save whole, and enforce 64 files / 64 MiB with deterministic eviction of
   unclaimed valid threads only. Corrupt/oversized known-schema files move to
   `quarantine/`; newer-schema files are left in place and never resumed. `/new`
   is in the shared vocabulary and both terminal frontends and moves the active
   pointer after clearing history, pending one-time approvals, and the failure
   ledger. Adapter, core, CLI, and launch/rollback tests cover the store
   round-trips, strict decode, quarantine, CAS and write failures, live/dead/
   invalid claims, retention and protected refusal, path/containment/link and
   Unix-mode checks, credential-shape refusal, metadata leakage, core
   seed/prune/clear, auto-resume to the provider with fresh composition,
   headless isolation, `/new`, scoped exclusion, and byte-intact thread files
   across self-update activation/rollback. The claims-are-advisory and
   staged-write residuals stand; desktop/scoped threads and thread pickers,
   `/threads`, `/resume`, titles, search, delete, and export are deferred.

**Personal prompt acceptance (Windows, 2026-11-25).** `prompt.md` beside the
trusted user configuration (default `~/.siralos/prompt.md`) is read once at
session startup through the bounded complete-read primitive at 64 KiB. An
absent or blank file uses the built-in guidance; an unreadable, oversized, or
non-UTF-8 file is reported through the existing startup-notice path as
`siralos: personal prompt not applied: ...`. The text is one labeled stable
segment (`siralos-personal-prompt`, title `Personal prompt`) after the built-in
instructions and before SessionSkills and `ApplicationProjectionConfig`, so the
TUI, stdio, and scoped paths share the same projection; it is guidance only and
does not change Host permission checks. `/context` renders `System guidance:`
entries from the projection with source, title, bytes, and a bounded sanitized
preview, but only when the personal prompt segment is present; the existing
terminal sanitizer remains the output boundary. Without a personal prompt the
inspector claim is byte-identical to dcd6cad, so saved Pinned/Frozen bindings
stay fresh. Observed with the real Windows CLI and a loopback provider: with no
file, the first request was 5,136 bytes with no `[Personal prompt]`. A new
session with prompt A produced a 5,180-byte request with exactly one
`[Personal prompt]` carrying `PROMPT-A: alpha guidance`, and `/context` showed
`prompt.md [Personal prompt]` with that preview. Editing the file to prompt B in
that active session left the next 5,259-byte request carrying exactly one A and
no B, and `/context` still showed A. A restarted session produced a 5,178-byte
request with exactly one B, and `/context` showed B. In a scoped `--permissions`
TUI run, all four provider requests carried the personal prompt once; the
allowed read returned `SCOPED-NOTE-MARKER`, while the denied read returned
`Path is denied by the Host read policy.` after the picker applied
`1 item(s) denied`. Focused tests cover the absent/loaded/invalid loader
states, the `/context` guidance source and preview, and the startup notice.
Full gate: **1,737 passed, 4 ignored**; differential **304/304**; reachability
**54/189**. Linux remains deferred.

**Personal prompt upgrade compatibility (Windows, 2026-11-26).** The guidance
section is rendered only when the projection carries the
`siralos-personal-prompt` segment. A frozen profile bound to the no-file claim
digest recorded at dcd6cad
(`85f6506e3e2dea90ce48221ced03904c847ba1dd6420ef18733284118d05c973`) reports
`Context control: context claim fresh (bound ...)`, and the same inspector
output has no `System guidance:` section. A loaded `prompt.md` still adds the
`System guidance:` section with its source and bounded preview. The regression
test `pre_prompt_context_digest_stays_fresh_and_a_loaded_prompt_is_visible`
observes both behaviors; it fails against the 4138341 output and passes here.

**Built-in Windows desktop proof (2026-11-26).** The opt-in
`siralos --desktop` opens a native conversation and Tool Failures view over
the same scoped Host worker as the terminal. The combined binary was built
with `cargo build --locked --bin siralos`, then exercised through the real
native controls against a synthetic loopback provider and isolated
`%TEMP%\opencode\siralos-desktop-combined-verify` fixtures. The startup
picker uses native CheckBox rows: a real click unchecked `private.txt`,
`public.txt` stayed checked, `nested/` opened through its Open button, Up
returned to `Workspace root`, and Apply reported
`read scope active: 1 item(s) denied; Edit off for this run`. The chat showed
the assistant reply with `PUBLIC-MARKER-COMBINED-91BC` and `FIXTURE-DONE`,
and Tool Failures showed
`read: Path is denied by the Host read policy.` Across the three captured
provider requests, the allowed `public.txt` bytes appeared once and no
`private.txt` bytes appeared. All four runs exited with code 0. They used
the same driver, one mode per run:

```powershell
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:TEMP\opencode\siralos-desktop-combined-verify\drive.ps1" -Mode read
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:TEMP\opencode\siralos-desktop-combined-verify\drive.ps1" -Mode picker-cancel
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:TEMP\opencode\siralos-desktop-combined-verify\drive.ps1" -Mode outside-allow
powershell.exe -NoProfile -ExecutionPolicy Bypass -File "$env:TEMP\opencode\siralos-desktop-combined-verify\drive.ps1" -Mode outside-cancel
```

The same picker's Cancel exited with code 0 before any worker window appeared
and with zero provider requests. The outside-file flow reached the native
`Select one outside file` dialog and the real approval popup (`Tool:
outside.read`, the verified `\\?\` target, `Operation: Read`, `Scope: Once`,
`Size: 28 bytes`). Allow Once produced exactly one provider request carrying
the allowed outside bytes and a model reply; Cancel closed the popup,
returned the Host denial to the model, and left the outside bytes out of all
three provider requests.

**Phase 6 integrated desktop candidate (2026-11-26).** The finished
ampersand/prompt-delivery and per-Profile layout lanes were merged into this
checkout. The Read picker keeps literal ampersands visible: the Win32 caption
carries `R&&D.txt`, so the label shows `R&D.txt`, while `RD.txt` stays
distinct. Prompt delivery keeps the single worker byte limit; an oversize
prompt shows `Prompt is too long. Shorten it and send again.`, reaches no
provider request, and the next normal prompt still runs. The prompt
`TextInput` now sets the native limit to `MAX_COMMAND_STRING_BYTES + 1`
(65,537). On the primary binary the real edit control reported
`EM_GETLIMITTEXT=30000` before and `65537` after. A `WM_SETTEXT` payload probe
then carried a 40,000-character ASCII prompt ending in `END-LIMIT-40K` to the
provider with `userLength=40000`; a 65,537-character prompt kept the request
count at 1, showed `Prompt is too long. Shorten it and send again.`, and a
21-character follow-up made request 2. The direct control measurement covers
the native limit; the `WM_SETTEXT` payload covers the existing worker handling.
Evidence: `%TEMP%\opencode\siralos-desktop-limit-verify\evidence-before.txt`
and `evidence-after.txt`. The Tool Failures
pane has two widths, and the chosen width is stored per effective Profile as
one bounded token beside the trusted user configuration. Root A was widened,
root B opened with the same saved wide choice, and reopening root A kept it;
each launch read its own `NOTE-A`/`NOTE-B` marker through the Host. A third
root with the same display name but a different effective policy digest kept a
separate narrow token. The native drivers
`%TEMP%\opencode\siralos-desktop-amp-prompt-verify\drive.ps1` and
`%TEMP%\opencode\siralos-layout-verify.ps1` passed against the integrated
`target\debug\siralos.exe`, including five layout launches, the two saved
tokens, and the actual project markers; the layout result log is
`%TEMP%\opencode\siralos-layout-e2e-integrated-result.log`.

Focused checks: `cargo test --locked -p siralos-cli --lib desktop` passed 17
tests, `... --lib layout` passed 9, `... --lib prompt_delivery` passed 2, and
`... --lib native_caption` passed 1. The full Windows gate,
`npm.cmd run check`, exited 0 on this integrated tree after the native limit
fix: 1,756 Rust tests
passed, 0 failed, 4 ignored; differential parity 304/304 applicable required
scenarios with 4 explicit platform skips and 1 accepted informational
deviation; reachability 54/192; formatting and clippy passed. Documentation
truth passed with only three absent `node_modules/@siralos/*` warnings. The
promised Phase 6 desktop slice is complete for chat, Tool Failures, the Read
explorer, outside-file approval, and the two-width per-Profile layout; Linux
remains deferred. Generated views, installation, and recovery remain later
delivery-order work.

**Scoped Edit experiment handoff (2026-11-26).** The independent Windows
scoped Edit experiment, in its detached proof checkout, completed six focused
synthetic Windows tests and 304/304 applicable pinned differential cases. The
experiment stages bytes, relocates the current pathname into quarantine,
checks the displaced file ID, and uses a no-clobber link. The first
displacement and the parent/root were not bound to authorized handles, so it
does not meet the scoped effect boundary. Scoped Edit remains unavailable,
and no proof code moved into this integration. The detached full gate hit
disk exhaustion, so the claim is limited to the completed probes; controlled
builds remain gated.

A separate disposable Windows 10 x64 build 19045 fixture then passed a
retained source handle, a non-null authorized parent `RootDirectory`, and the
relative leaf to `SetFileInformationByHandle(FileRenameInfo)` with replacement
disabled; the call returned `FALSE` / `ERROR_INVALID_PARAMETER` (87) at the
first displacement. The fixture recorded no successful move, install, or
rollback. This covers Win32's documented `FileRenameInfo` shape only; other
alternative native routes remain unverified here, and the existing
no-clobber/checkpoint contract and unavailable scoped Edit are unchanged.

The independent temporary proof (`%TEMP%\opencode\siralos-filerename-ntset-proof.ps1`)
then exercised `NtSetInformationFile(FileRenameInformation)` on Windows 10 x64
build 19045 with retained source and directory handles and replacement
disabled. Directly observed: success moved the same file ID to the held
directory while the different cwd's same-named control stayed unchanged;
collision returned `STATUS_OBJECT_NAME_COLLISION` (`0xC0000035`) and preserved
both file IDs and contents; the fixture restored the original file with its
same ID. This is a measured primitive result, not a release claim. Approval,
checkpoints, crash recovery, path traversal, and complete scoped mutation
remain unverified. Product scoped Edit remains unavailable, the current
hard-link contract is unchanged, and a production raw native adapter would
require the owner to approve an ADR 0041 scope change and the necessary
existing `windows-sys` features.

A separate disposable Windows 10 x64 build 19045 fixture ran
`NtSetInformationFile(FileRenameInformation)` for the held original, then
ordinary `FileLinkInformation` (11, replacement disabled) for the staged
install and restore link. It installed the held staged object in the held
destination directory with the same file ID and bytes, left the same-named cwd
control intact, refused the occupied leaf with `STATUS_OBJECT_NAME_COLLISION`
(`0xC0000035`, Win32 183) while keeping both files and IDs, and restored the
held original's bytes and ID through an exclusive link. The cross-directory
stage/destination/restore arrangement exercised the supplied directory handle
while cwd was elsewhere. Proof: `%TEMP%\opencode\siralos-filelink-result.log`,
`RESULT=PASS`, `fixture_exit=0`.

A same-directory Windows 10 x64 build 19045 fixture
(`%TEMP%\opencode\siralos-samedir-result.log`, `RESULT=PASS`,
`fixture_exit=0`) held original and staged files with `GENERIC_READ | DELETE`
and `FILE_SHARE_READ` only; a separate test-owned `GENERIC_WRITE | DELETE`
open on the original returned `ERROR_SHARING_VIOLATION` (32). The retained
original moved to the sibling quarantine, an exclusive hard link from the
retained staged file published at the actual original leaf with the staged ID
and bytes, and the original's IDs/bytes survived in quarantine; a second
simple case restored the vacated original leaf with its prior ID and bytes.
The audited Rust adapter is Windows-test-gated;
`cargo test --locked -p siralos-adapters --lib handle_mutation` passed 4 tests
covering the held-file sharing refusal, same-folder quarantine, occupied-leaf
collision with bytes preserved, cross-directory exclusive install, restore link
from the held original, and single-unit rename/link destination leaves. Durable staging and full Host permission, exact
approval, checkpoint and recovery proof, and actual scoped edit remain pending.
The proven hard-link contract is preserved. The owner-approved ADR 0041
amendment accepts the audited native mutation adapter in addition to
enumeration; Host path grant, exact approval, checkpoint integration, and
recovery remain pending. Scoped Edit remains unavailable, and Phase 2 remains
open.

The current `SessionReadScope` holds Read rules only, and
`compose_session_with_scope_inner` registers `EditTool` only outside a scoped
session, so a scoped Edit route needs an explicit per-path Edit grant. The
existing Host approval digest binds tool, canonical input, and task revision,
while the current Edit preview reads by pathname and `execute_edit` obtains the
preimage after approval; the scoped route must bind the prepared file identity
and before/after bytes before checkpoint creation and the irreversible effect,
within the existing exact-approval contract; the recorded Windows rename/link
probes and the owner-approved audited adapter are now accepted primitive
evidence, while the per-path grant, exact approval, checkpoint, and recovery
integration remain pending. The existing checkpoint format/workflow can be
reused where it covers the operation, and an interruption between quarantine
and install must leave the original recoverable.

Interop follow-up (2026-11-26): the detached `windows-scoped-edit-proof`
worktree's test-only `held_edit_preparation` addition to `handle_read.rs`
passed two Windows Rust tests plus fmt, clippy, and architecture. It used the
existing `cap` no-follow route, retained parent and original handles under
`GENERIC_READ | DELETE` with `FILE_SHARE_READ`, read the exact bounded
preimage, exclusively staged and synced bytes through the retained parent with
read sharing, and kept an occupied stage file unchanged; this is preparation
evidence only. A disposable cleanup fixture
(`%TEMP%\opencode\siralos-cleanup-result.log`) passed: `ReOpenFile` for
delete-on-close under the verified hold was refused with error 32, while native
`FileDispositionInformation` on the held staged and quarantined handles removed
those two temporary names on close, preserving the published hard link's file
ID and bytes and the unrelated fixture. The production cleanup extension remains
a pending owner decision under the exact two-operation ADR; scoped Edit remains
unavailable pending Host verification.

Combined held-edit checkpoint proof (2026-11-26). One Windows-only Rust test
in the adapter workspace test module (`handle_mutation.rs`,
`held_preparation_checkpoint_quarantine_and_link_join`) joined the previously
separate preparation and mutation evidence using only existing boundaries. It
walked to the leaf with no-follow `cap` opens, held the original with
`GENERIC_READ | DELETE` and `FILE_SHARE_READ`, read the exact bounded preimage
from that handle, staged and synced replacement bytes exclusively through the
retained parent, and created a prepared checkpoint with the exact preimage
through the existing `CheckpointStore`/`create_checkpoint` API before
displacement. The two approved native calls then moved the held original to a
distinct sibling quarantine leaf and linked the staged object to the original
leaf without replacement. The test verified the published file ID and bytes,
the quarantined original ID and bytes, an unrelated control file, and the
stored preimage; it finalized with `mark_state(Applied)` and reopened a fresh
`open_checkpoint_store` instance to reload the record and preimage. In the same
fixture, a second installation was intentionally declined after quarantine; its
prepared record and original quarantine remained reloadable and byte-exact
while a newer file at the original leaf stayed unchanged. All effects were
test-owned temporary files and synthetic checkpoint inputs; no crash was
simulated and no recovery machinery was added. Focused evidence:
`cargo test --locked -p siralos-adapters --lib handle_mutation` passed 5 tests
(the new test plus the prior four);
`cargo clippy --locked -p siralos-adapters --lib --tests -- -D warnings`,
`cargo fmt --all --check`, `npm.cmd run check:rust`, and `git diff --check`
passed. This is test-only
integration evidence: product scoped Edit remains unavailable, and the Host
path grant, exact approval, real recovery, and cleanup remain pending, with
cleanup still the owner decision under the exact two-operation ADR.

Prepared-approval core and Host route (2026-11-26). Primary
`crates/siralos-core` was verified clean at `cd36911` before the copy; the
reviewed five-file integration from the detached `desktop-ui-polish` tree is
now the only core change: the five files under
`crates/siralos-core/src/tool/` (approval.rs, registry.rs, session.rs,
mod.rs, tests.rs).
`prepared_approval_gate` samples cancellation before matching either resolver
result, `prepared_action_digest` is domain-separated from the legacy action
digest, and the pinned legacy digest value remains unchanged. `cargo test
--locked -p siralos-core --lib` passed 552 tests, including the focused
prepared-approval tests and the legacy digest assertion. No other detached
core, desktop overlay, lock, or unrelated tree change moved.

One new Windows-only adapter Host test
(`handle_mutation.rs::scoped_host::prepared_host_route_edits_one_exact_file_and_denies_the_edit_scope`)
drives a private `ScopedEditTool` through `ToolRegistry` and
`SiralosApplication`. Its test-only exact-file scopes use the existing
component path evaluator: Read allows `allowed/note.txt` and
`allowed/other.txt`, while Edit is root-denied except `allowed/note.txt`. The
tool checks both scopes before preparation. A denied edit of
`allowed/other.txt` returned the prepared-action refusal with no checkpoint and
no byte or identity change. The allowed edit held the regular non-link
original, read the exact bounded preimage, presented a preview and binding
carrying the held file identity and before/after hashes to the test reviewer,
took one exact resolver approval, staged and synced the replacement through the
retained parent, created the checkpoint with the exact preimage before
displacement, moved the held original to quarantine, published the staged
object at the original leaf, verified published identity/bytes and quarantine
identity/preimage, finalized the checkpoint as applied, and reopened the store.
The test-only route is off product. The earlier combined proof's skipped
install remains preimage evidence only; no crash recovery is claimed.

Focused checks: `cargo test --locked -p siralos-core --lib` (552 passed),
`cargo test --locked -p siralos-adapters --lib handle_mutation` (6 passed, the
new Host test plus the prior five),
`cargo test --locked -p siralos-adapters --lib mutation_tools` (35 passed),
`cargo clippy --locked -p siralos-core -p siralos-adapters --lib --tests -- -D warnings`,
`cargo fmt --all --check`, `npm.cmd run check:rust`, and `git diff --check`
passed. Product scoped Edit remains unavailable. Still pending: the product
Host path grant and exact approval integration, a real frontend, the production
cleanup extension (owner approval for `FileDispositionInformation`), real
recovery, the release gate, and Linux. Full Windows gate after this integration
(2026-11-26): `npm.cmd run check` exited 0 with 1,678 workspace and 95 harness
Rust tests passed (4 ignored total), differential 304/304 applicable required
with 4 explicit platform skips and 1 accepted informational deviation, and
reachability 54/192; product scoped Edit, production cleanup owner approval, and
native UI integration remain unfinished.

### Evidence by original phase

**Phase 0 is complete.** The standard harness contract, platform scope, and
Windows executable baseline are recorded together. The first reference plugin
is a read-only Rust source outline built as a WebAssembly component on Linux
x86-64. The Windows terminal UI is the first target for the permission explorer.
[Phase 0 contract and baseline](docs/research/2026-11-11-phase-0-contract.md).

The local baseline uses product source at `07ee812`. The Windows
`npm run check` log records 1,759 passing Rust tests, 2 ignored tests, and
parity on 351/351 applicable required differential cases, with 4 platform
skips and 1 accepted informational deviation.

**Phase 1 is complete.** The working Host now owns its own session resources,
tells the truth about reading, and no longer ships replay vocabulary or replay
fixtures as product surface.

_Session ownership._ `compose_session` takes a callback
(`run: impl for<'s> FnOnce(SessionComposition<'s>) -> R`) and returns its
result, so the provider and the tool registry are ordinary locals of the
composition frame and no session can outlive them. Both production
`Box::leak` calls are gone from
`crates/siralos-cli/src/interactive/session.rs`; the `for<'s>` binder is what
makes the guarantee structural rather than conventional. The stdio loop,
`run_headless`, `run_evaluation`, and the TUI worker thread all compose inside
their own callback. Replay-flush ordering and `/model`/`/reload` access to the
same provider are unchanged, because both now run inside the callback's scope.

Teardown evidence:
`a_composed_session_releases_its_provider_on_teardown` composes a
`record-replay` generic-provider profile twice; each callback asserts the
provider holds its own recorder clone (`Rc::strong_count >= 2`, so the check
cannot pass vacuously) and starts a real turn that is cancelled before the
first provider poll, and the test verifies recorder release after each
composition exits. The old `Box::leak` composition would have kept the recorder
alive for the process — inferred from the old source, not observed by reverting
it here. The registry and its boxed tools drop at the same scope exit.

_One read tool._ The live registry is `workspace.list`, `workspace.search`,
`read`, `write`, `edit`, `bash` — the duplicate `workspace.read` registration
is gone. The live `read` schema is exact-only (required `path`, optional
one-based `startLine` and inclusive `endLine`, optional `mode` accepting only
`"exact"`), and `structural`, `summary`, and unknown modes are refused with
`InvalidInput` before any file is opened. The `workspace.read` capability id
(which `[profile.permissions]` addresses by that name, and which governs
`read`, `workspace.list`, and `workspace.search`), the exact result fields
(including the complete-file SHA-256 and the nullable `revision`), and the
legacy `WorkspaceReadTool` definition are unchanged for pinned replay. The
other two keys follow the same rule: `workspace.write` governs `write` and
`edit`, and `process.execute` governs `bash`.

Loopback evidence (the Phase 0 fixture, rerun against this tree): the captured
request carried `read` exactly once and no `workspace.read`; the run completed
one real read round and returned `needle in hay`, with `revision: null` and the
file's SHA-256. Corpus v92, its manifest, the expectation records, and the
frozen oracle are byte-identical — the pinned read cases drive the legacy
`WorkspaceReadTool`. Route-bound replay recordings produced against the old
projected tool list no longer match: the request digest covers tool names,
descriptions, and schemas, so any recording whose request advertised the old
tool list must be recorded again — including text-only responses, whose
requests carried that same list. That is a fixture refresh, not a corpus
amendment, and request-digest validation stays as it is.

_Replay extraction._ The frozen command catalog moved out of `siralos-core`
into `harness/src/replay_commands.rs` (51 entries, order, wording, revision
algorithm, and catalog tests preserved); `siralos-core` no longer exports a
`commands` module. The four replay fakes and their fixture types moved into a
private harness module; the real resolver, the real normalization, and the
deterministic fake provider stay in the adapters. The remaining candidate
groups carry recorded dispositions in the
[audit's Phase 1 section](docs/research/2026-11-03-harness-simplification-audit.md#phase-1-extraction-dispositions):
the task/planning/executor cluster was extracted into the harness in Phase 8,
the unavailable visual/interaction/QA/profiling workflows were retired at
corpus v93; the knowledge module was retired at corpus v94; and the remaining
reference/research/doctor code and the historical security table are deferred
with their live- and replay-caller evidence.

_Verification._ `npm run check` passes end to end on this tree: format, lint,
documentation links, documentation truth, project context, identity, public
hygiene, secret hygiene, the Rust architecture check, the reachability ratchet,
Rust format, clippy with warnings denied, and the test gate (siralos-adapters
538, domain-conformance 28, siralos-cli 436, siralos-core 681, siralos-harness
80 with 2 ignored — 1,763 passed, 0 failed). `npm run check:differential` holds
parity on **351/351 applicable required scenarios**, with four explicit platform
skips and one accepted informational deviation.
[Overhaul plan](docs/research/2026-11-04-overhaul-phases.md#L208).

**Phase 2a has one landed slice; the phase stays open.** A Host read policy now
reaches the real `read`, `workspace.list`, and `workspace.search` tools.

`ReadPolicy` in `siralos-core::tool::permission` is one root rule plus explicit
rules. An exact file rule matches only its own path components; a folder rule
matches its own path and every descendant, including files created after the
policy was built, because the decision is derived per request from the target's
components. Matching is by component, so a folder rule covers everything
beneath it and never a sibling whose name merely starts the same way. The most
specific explicit rule wins, and the root rule is the fallback. It only
narrows: capability policy and the protected-path classifiers stay their own
gates.

`read_file`, `list_directory`, and `search` decide the resolved
workspace-relative path right after the excluded-directory and protected-path
checks. A denied target is rejected before any content read and before descent
into a denied directory; canonical resolution can touch the filesystem before
that decision, and the bounded reader takes its `symlink_metadata` snapshot
after authorization and before opening. A denied child is dropped from listing
output before it is statted, and search skips a denied directory before
descending and a denied file before it is opened. The tools gained
`with_read_policy`; `new()` stays allow-all, so the CLI defaults are unchanged
and the frozen `workspace.read` adapter is byte-identical. Module host effects
and the UI feeds pass allow-all explicitly: they are gated by capability
grants, not by this policy. Rules come from the trusted fixture only — no
profile syntax, persistence, UI, or command surface was added.

Coverage: five core decision tests and five adapter tests drive the real tool
execute paths and the bridge. An allowed file is read, listed, and found; a file
explicitly denied inside the same allowed folder is denied by direct read,
absent from the listing, and absent from search with `scannedFiles` proving it
was never opened; an exact file allow covers that path and not a child beneath
it; a file created after the policy inherits its folder rule; the lookalike
sibling folder stays denied by the root rule; a policy that allows everything
still cannot widen protected paths or containment; a Windows case variant cannot
address the denied file; and a portable test verifies that the allow-all helper
accepts `a:notes.txt`, a valid POSIX filename the request parser reads as
drive-prefixed. Preservation of Unix list and search results is inferred from
the call sites; Unix filesystem behavior remains unverified.

**Claim boundary.** This records policy application at the effect boundary, not
identity-bound enforcement. The decision uses the same resolved path the
security checks use, but nothing binds the opened object to that path: the
bounded reader captures its `symlink_metadata` snapshot after authorization and
before opening the file, and the post-open check compares the handle against
that snapshot (Unix device/inode, Windows size and modification time), while
[SECURITY.md](SECURITY.md) already states that canonicalize-then-open does not
bind the opened object against a same-user substitution between validation and
open. Identity-bound enforcement is therefore **unknown** for that route, and
no scoped route is exposed in the CLI. Remaining for 2a: edit, outside-root
grants, in-session revocation, and directory enumeration on the same handle
basis.

**A handle-bound exact read is now proven on Windows x86-64, tests only at the
time of this proof.** The route is now the Windows production `read` for the
one-run `siralos --permissions` session (promoted 2026-11-17; the ordinary
launch keeps the pathname route). The
scoped route starts from a workspace directory handle the fixture opened and
never re-resolves an authorized name. It walks the parent components one
validated component per open, each relative to the handle opened before it and
each checked for a reparse point through its own handle metadata before it is
used for traversal. The leaf is opened with no-follow, checked through its
handle for a reparse point and for being a regular file, and its
workspace-relative name is derived from the held root and leaf handles
(`winx::file::get_file_path`) before any content read; that derived name — not
the requested spelling — is re-gated against exclusion, protected paths, and
the scope policy, and non-normal, non-UTF-8, or stream/device spellings are
refused. Bytes come from that same verified handle. On Windows every step is a
root-directory-relative `NtCreateFile` with `FILE_OPEN_REPARSE_POINT`, so the
authorized object and the source of the bytes are the same handle.

The route reuses both projections instead of restating them: `project_read_bytes`
owns the bytes-to-outcome mapping and `map_read_outcome` the tool-result
mapping, so line ranges, the complete-file SHA-256, the non-exact dispositions,
and safe error text are identical by construction. It was `#[cfg(test)]`
throughout until the 2026-11-17 promotion — module, tool adapter, and the
`cap-std`/`cap-fs-ext`/`cap-primitives` and Windows-only `winx` dependencies —
so ordinary launches, the frozen `workspace.read` adapter, and pinned replay are
untouched; the one-run scoped session uses it. Both lockfiles now resolve the
cap crates at 4.0.2.

Observed on Windows x86-64: an allowed file returns exactly the pathname
route's result including the complete-file hash of the authorized bytes; a
policy-denied file and a protected path refuse before the walk begins; with
the trusted root handle acquired first and a normal read proven, a junction
replacing the parent folder between requests refuses with a denial instead of
reading the outside content; and holding the parent with a no-follow open from
the trusted root makes the platform refuse a rename of that directory with a
sharing violation (`os error 32`), while the same rename succeeds once the
handle is dropped.

Unverified for this proof: no Unix run (the slice targets Windows, and no
supported handle-to-name query is used there, so the route refuses by
construction); and the redirected-leaf case, which is an opt-in ignored test
because the claim needs a real file symlink. On this host that fixture cannot
even be created — the opt-in run fails with `os error 1314` ("a required
privilege is not held by the client") — so the row stays unverified rather than
passing, and the ignored test fails loudly with a setup message instead of
counting a missing fixture as a pass. On a host where file symlinks are
permitted: `cargo test --locked -p siralos-adapters --lib
the_handle_bound_read_refuses_a_redirected_leaf -- --ignored --nocapture`.

**A handle-bound `workspace.list` is now proven on Windows x86-64, tests only at
the time of this proof.** It is now also the Windows production listing for the
one-run `siralos --permissions` session (promoted 2026-11-17; ordinary launches
keep the pathname route).
The pinned primitives cannot do this: `cap_std::fs::Dir::entries()` reaches
`cap_primitives::fs::read_base_dir`, which on Windows rebuilds a pathname with
`concatenate` and calls `std::fs::read_dir(full_path)`
(`cap-primitives-4.0.2/src/windows/fs/read_dir_inner.rs:21-30`; 4.0.3 is
identical). No locked crate enumerates a directory from a handle, so
[ADR 0041](docs/adr/0041-adapter-scoped-unsafe-waiver.md) authorizes audited
handle-based primitives: the workspace keeps `unsafe_code = "forbid"`,
`siralos-adapters` restates the workspace lint table with `unsafe_code = "deny"`
(Cargo cannot mix inheritance with an override), and only the exact audited
Windows-only files may carry the waiver. The architecture check enforces the
crate, the value, the drift from the workspace table, the exact paths, the
Windows gate, and a `SAFETY:` note per unsafe block.

The receiving call is
`GetFileInformationByHandleEx(handle, FileIdBothDirectoryRestartInfo, …)` on the
directory handle the scoped walk opened, and `FileIdBothDirectoryInfo` for later
batches of the same scan — never a pathname. Each scan owns its cursor by
restarting, so Windows' per-handle resume cannot leak position between scans.
The buffer is 8-byte aligned and bounded: the initial size is validated before
allocation (below the API minimum or above the ceiling is a typed refusal, not
`ERROR_BAD_LENGTH` from the kernel), it grows only on `ERROR_MORE_DATA`, and it
refuses once the ceiling is reached (1 MiB by default).

Record parsing is safe code over a byte view: a nonzero next offset must be
8-byte aligned, must advance, and must leave room for the next header; every
name is bounded by its own record before any typed slice is built; and a record
whose name is not valid UTF-16 is skipped while the cursor still advances, so
one bad name cannot end the batch. The record budget is charged per record
(except `.` and `..`) and carried across batches, so an undecodable record
consumes a slot even though it returns no name, and end-of-enumeration is
detected from the record count rather than from the number of names returned.
Both buffer limits must be multiples of eight and are validated before
allocation.

Observed on Windows x86-64 through the `ScopedListTool` (test-only at the time;
now the production scoped tool): listing an
allowed directory returns exactly the pathname route's result (names, relative
paths, kinds, sizes, and summary); a policy-denied child is omitted; protected
configuration (`.git`) is omitted under an allow-everything policy; a junction
replacing the listed directory between requests refuses with a denial; the
**sequential-restart** test scans one held directory handle twice and both scans
return the expected nonempty listing; a 200-byte-first-buffer scan of a
long-named entry completes (the `ERROR_MORE_DATA` growth path) while the same
fixture at a 200-byte ceiling refuses with the typed buffer-bound error; and the
list projection still observes cancellation after enumeration, so a listing that
completes is reported as cancelled rather than as success.

The **synthetic parser tests** are separate from that restart test: they build
record buffers directly and pin the record budget (two batches sharing one
budget, with an undecodable record consuming a slot), the record-local name
bound (a name crossing its own record while fitting the buffer), the aligned and
advancing chain rules, the skip-and-continue behavior for an undecodable name,
and the unaligned-limit refusals.

**A handle-bound `workspace.search` is now proven on Windows x86-64, tests only
at the time of this proof.** It is now also the Windows production search for
the one-run `siralos --permissions` session (promoted 2026-11-17; ordinary
launches keep the pathname route). The `ScopedSearchTool` (test-only at the
time; now the production scoped tool) opens one trusted workspace `Dir`, walks
the requested root one component per no-follow open, verifies each opened object
through its handle, and gates the workspace-relative name derived from that
handle. Inside the walk, every directory is enumerated with
`handle_dir`/`GetFileInformationByHandleEx` on its own handle
(`FileIdBothDirectoryRestartInfo` for the first batch), each child is gated
before it is opened, and each file's bytes come from
`read_complete_bounded` on the verified file handle.

Four pieces are shared with the pathname route rather than reimplemented: the
line matcher `scan_file_lines`, the ordering `compare_matches`, the outcome
projection `map_search_outcome`, and the limit types `WorkspaceLimits` and
`TruncationReason`.

Traversal accounting, as implemented: one record budget is carried across every
directory; each directory is scanned for `remaining + 1` records so the single
lookahead record can only prove overflow, and a directory that ends exactly at
the budget is processed normally; charged records include undecodable and
policy-filtered names, and a charged record with an undecodable name is added to
`skippedFiles` because it consumed a slot and yielded no entry. On overflow the
scanner reports whether the lookahead record itself was undecodable, so only the
in-budget undecodable records are added before `EntryBudget` is returned. The
scan polls a private synchronous stop check before every Win32 query, before a
`ERROR_MORE_DATA` retry, before a completed batch is handled, and once more
immediately before it reports completion — so EOF, an empty batch, and record-cap
exhaustion all observe a stop that arrived during the final batch. Cancellation
surfaces as `Cancelled` and deadline expiry as `TimeBudget`; the deadline is also
checked immediately before a file's bytes are read, and `scannedFiles` is counted
only at that point, after the stop checks.

Observed on Windows x86-64: the complete ordinary and scoped results are equal
for a nested allowed tree with several matches; an exact-fit budget (one record,
one-record budget) also matches the live route exactly — one match,
`scannedFiles == 1`, no truncation; a denied file and a denied subtree contribute
no matches and `scannedFiles` reports only the allowed file; a junction replacing
a searched subtree contributes no matches while the rest of the tree still
searches; a three-entry budget spanning directories reports `EntryBudget`; a
zero-duration deadline reports `TimeBudget`; `maxResults` reports `MatchLimit`;
and a deterministic pre-cancelled signal reports cancellation. Both stop reasons
were exercised through the same private seam on a directory that needs several
Win32 batches (the scan completes one real batch and then stops), and a capped
one-file scan polls one final time before completion with a control run proving
the cap path. The undecodable accounting was exercised in both overflow shapes:
an undecodable in-budget record followed by a representable lookahead yields one
skip, and a representable record followed by an undecodable lookahead yields
none.

**An identity-bound edit of an existing file is blocked on Windows x86-64; the
evidence is a test-only fixture.** The live commit (`execute_edit` →
`StagedWrite::commit_if_digest`) checks the parent's retained identity, refuses
a target that is not a regular file, compares the caller's preimage digest
against whatever the target pathname currently names, and re-verifies the
staged object's identity and bytes. On Windows that retained parent identity is
its canonical path alone (`ParentIdentity` carries device/inode only on Unix),
the staged identity is length plus modified time, and the preimage check is
content. All of that is advisory with respect to the replacement itself. The
fixture exercised `std::fs::rename` end to end, and no retained check names the
object occupying the destination when the rename runs. Rust may reach
`FileRenameInfoEx` internally (this toolchain is 1.97.1). A later detached
probe drove the documented direct `SetFileInformationByHandle(FileRenameInfo)`
shape with caller-held handles; it was rejected at the first displacement and
is recorded in the Edit handoff below. Other alternative native routes remain
unverified here, and the blocker below stays the missing destination condition,
not which internal Win32 call this toolchain emits.

The assessed candidate is `FILE_RENAME_INFO` through
`SetFileInformationByHandle` (`FileRenameInfo`, and `FileRenameInfoEx` with its
flags), judged from Microsoft's contract and the pinned `windows-sys` binding.
The live commit evidence below drives the `std::fs::rename` route; the detached
follow-up drove this direct API once and was rejected at the first displacement.
Its contract binds the staged source by handle, the destination parent by
`RootDirectory` handle, the destination name, and replace-if-exists. It has no
field for the identity or revision expected at the destination, so it cannot
express "replace only if the current entry is still the approved object"; the
extended flags add POSIX replacement plus pin-state and storage-reserve policy,
not a destination condition. An OS-backed exclusion on the destination is
delete sharing: while a holder withholds `FILE_SHARE_DELETE`, a rename over
that name is refused, and a holder that shares delete no longer excludes a
POSIX-semantics replacement (`FileRenameInfoEx` with replace-if-exists and
POSIX semantics), though a plain rename can still fail while the handle is
open. `ReplaceFileW` is path-based for the same reason.

The OS-backed exclusion available here is a held destination handle without
`FILE_SHARE_DELETE`, and it excludes the authorized commit as well. Observed on
Windows x86-64, driving the real `commit_if_digest` route against test-owned
files: a same-bytes substitution of the target is committed — writing through a
witness hard link then changes the target, so the committed target is the
staged object, while the approved object, kept observable through another hard
link, still holds the preimage — so the digest gate is content-bound rather
than identity-bound; a stale target is refused as `TargetChanged` and keeps its
bytes; and while the target is held without delete sharing the same commit is
refused as `ReplaceFailed` (observed `os error 5`, access denied, preimage
intact) and then succeeds once the handle is dropped, so the refusal is the
exclusion and not a fixture defect.

Status: the Windows adapters already depend on `windows-sys` as a target
dependency, pinned with `Win32_Foundation`, `Win32_Storage_FileSystem`,
`Wdk_Storage_FileSystem`, and `Win32_System_IO` for ADR 0041's audited
handle-based enumeration and native rename/link adapter; it is not a
dev-dependency awaiting promotion. The owner accepted the one audited native
mutation adapter on 2026-11-26, and its focused Windows Rust tests cover the
tested same-folder rename, exclusive link/install, collision, and restore
primitives. The Windows rename contract still offers no destination-identity or
revision condition, so direct replacement remains content-bound and the race
would only narrow; Host path grant, exact approval, checkpoint integration,
recovery, and a production scoped Edit route remain pending, and Phase 2
remains open. Accepting a content-bound commit remains an owner decision
outside this slice, and no additional implementation proposal is recorded here.
The next Phase 2a slice was the one-time outside-folder read grant, recorded
below: it applies the proven handle-bound read route to a grant the user
approves and reuses the existing Windows target dependencies with no new
package or unsafe site. Unverified: no Unix run, so the same question is open
there; the `SetFileInformationByHandle(FileRenameInfo)` shape was rejected at
the first displacement; the audited `NtSetInformationFile` adapter is covered
by the focused tests and handoff above; no concurrent process interleaving
beyond the deterministic substitution and hold cases; and edit approval and
checkpoint integration was not exercised.

**A one-time outside-folder read is now available in the Windows
`--permissions` scoped session, promoted from the fixture.** The scoped session
exposes `outside.request` and `outside.read`. `outside.request` asks the user
for one exact absolute path in trusted terminal input, prepares one held-file
handle, and returns only an opaque resource identifier; selecting the file
performs no read. `outside.read` previews the requesting tool, the full verified
target, `Operation: Read`, and `Scope: Once`, then requires one-time approval.
Deny or Esc releases the prepared request with zero content reads, and a spent
identifier cannot prompt or read again. The host path stays in trusted UI; it
never enters provider messages or tool results. The fixture proof below remains
the regression surface for the held-handle verification.
The fixture opens and retains the trusted external parent by path, then opens
the leaf relative to that parent handle with no-follow and delete sharing
withheld. It verifies the opened object through the same handle for a reparse
point and regular-file type, derives its real name and full path from the held
parent and leaf handles, checks the handle-derived path against the original
workspace root, and applies the existing exclusion and protected-path
predicates to the exact UTF-8 full path after separator normalization. A full
path that is not exact UTF-8 text is refused before minting. Preparation mints
a fresh opaque identifier and keeps the leaf handle; the model receives only
the identifier, and the tool schema admits only that one key. Nothing is read
before approval. One pending slot is enforced, so a second preparation is
refused. The original workspace root is used only to establish the outside
boundary: its list, search, and read authority are unchanged.

The `outside.read` tool requires approval. Its `ApprovalPreview`
is the only place the verified absolute target appears (`Tool: outside.read`,
`Target:`, `Operation: Read`, `Scope: Once`, and the metadata size). Provider
requests,
tool results, result summaries, and denial text carry the identifier and no
path. The core ledger binds the tool name, canonical input (the identifier),
and task revision; the one pending slot binds that same request to the retained
handle, the fresh identifier, and a fixture-local policy revision. Presentation
is observational: it neither consumes nor settles the slot. An explicit denial
settles the slot inside the fixture's resolver wrapper before the verdict
returns to the Host, so a second call in the same model turn cannot re-present
the declined request. Execution takes the slot before any content I/O, then
checks the hard-denial flag, cancellation, the policy revision, the handle-path
recheck, and the retained handle's metadata before reading. The dispatch
lifecycle still settles any request left unspent after a refusal or
cancellation, so a stale, cancelled, or missing-approval request releases its
handle without a manual per-test release. Identifiers are
process-local counters and therefore guessable; guessing one only produces a
prompt whose preview shows the Host-prepared path, so authority stays with the
approval rather than the alias. Bytes come from `read_complete_bounded` on the
same handle shown to the approver, and `project_read_bytes` produces the
exact-read result with the identifier as its path.

Observed on Windows x86-64 through the real `SiralosApplication` dispatch with
a scripted provider and `SharedApprovalResolver`: the approval shows the exact
handle-derived target, Read, and Once; exactly one bounded read returns the
expected bytes and complete-file SHA-256; a replay neither prompts nor reads;
missing approval and an explicit denial read nothing; for the denial, the
scripted regression observes the slot empty at the first call's terminal
denial, a second request for the same declined resource in the same turn denied
without another resolver invocation, exactly one resolver invocation total, and
zero reads; an unknown identifier, a workspace path used as the identifier, and
a `path` input never prompt; a capability-policy
denial and a host-hard-denied resource never prompt, and a pre-recorded ledger
approval is also refused at execution; a policy revision advanced inside the
resolver after it checks the preview then approved still refuses at execution
(`stale`), with zero reads and the slot settled; a revision advanced before
presentation refuses without a prompt; a substitution attempted before
presentation and another attempted inside the resolver after the preview are
both refused by the delete-sharing guard on the retained leaf handle, and the
valid request reads the original bytes; renaming the parent entry or an
ancestor is refused while the open handles are held, and the valid request
still reads the original; a cancellation driven through
`SiralosApplication::cancel` reports cancellation, performs no provider turn or
read, and settles the slot; and the absolute path appears only in the captured
approval request (checked in plain and Debug/JSON-escaped forms; injecting the
path into the result made that check fail) while a sibling file's bytes never
enter the transcript. A test-only poisoned display path, set directly on the
fixture state, is also dispatched through the Host and refuses with
"approved target path changed" before reading.

Direct adapter checks, separate from Host dispatch: preparation refuses an
invalid name, a protected leaf, an ordinary file under a `.siralos` or
`node_modules` parent (the protected-path and exclusion predicates are
exercised independently, and the full-path check is load-bearing for both
parent cases), a non-regular leaf, a workspace-internal parent, and a
case-variant leaf spelling; a second preparation is refused while a slot is
pending; a pre-cancelled tool call and a spent identifier are refused and
release the slot; and a handle opened with the default share mode shows the
same rename succeeds, so the guarded leaf's withheld delete sharing is what
refuses the prepared cases. A separate handle check shows the retained handle
reads the original bytes after the name is replaced.

Unverified: no Unix run (the route is Windows-only and the name derivation is
Windows-only); the proof binds the held object, not a content snapshot, so an
in-place content change to the approved object between approval and read is not
detected while write sharing is allowed; the ancestor-rename refusal is
evidence local to this host with open descendant handles, not a general Windows
rule; for the same guarded object, ordinary Windows sharing checks also reject
a guarded open when an existing handle already has DELETE access
([CreateFileW](https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-createfilew#parameters)),
so preparation fails closed rather than proceeding without the guard; the
handle-path recheck is supplementary to the delete-sharing guard, and the
poisoned-path simulation is its direct check; decline settlement is exercised
by the scripted resolver and the worker's settlement wrapper, not by live
terminal approval; and
session-wide grants, revocation of retained context, and outside-folder edits
remain later slices. The route is now the Windows scoped production path; the
fixture remains its regression surface. The path prompt is trusted terminal
input, the worker installs the approval settlement wrapper, and the ordinary
CLI has no outside route.

**A Windows x86-64 fixture now covers Read revocation between completed
turns.** `read_revocation_between_completed_turns_drops_old_context` drives one
successful handle-bound read in an application with `ProjectionService`
enabled and a projection segment derived from the file, then ends that idle
application and drops its registry. A fresh application, approval ledger,
projection service, and safe-guidance-only config rebuild against the same
workspace with a `ReadPolicy` that denies `allowed/secret.txt` and still
allows `allowed/note.txt`; the `workspace.read` capability stays allowed.
Observed: before the cutover the revoked file marker `needle in secret`
appeared in the raw successful result, the typed follow-up provider result,
and the file-derived system segment; after the cutover the old `old-read` call
ID is absent from new messages, and both revoked markers (the file marker and
the synthetic segment marker) are absent from new messages and system text.
The revoked `allowed/secret.txt` read is a typed denial from the file rule
(`Path is denied by the Host read policy.`), and the allowed sibling
`allowed/note.txt` read succeeds with `needle in note` in the typed follow-up
result. The result covers replacement of an idle Windows application and
registry; Phase 2a stays open. At that milestone this was not live explorer
control, active-turn cancellation, child-process revocation, persisted
context, or recall of already transmitted bytes; a later Phase 2a/6 slice adds
active-turn cancellation for the generic streaming path.

**The first Windows Read permission control is available through
`siralos --permissions`.** The opt-in entry runs a pre-worker screen titled
"Workspace Read permissions" over the launch folder's eligible immediate files
and folders. Only immediate entries are selectable; a folder checkbox covers
its existing and future contents. Up/Down selects, Space toggles Read, Enter
applies, and Esc cancels before a worker is started. The picker uses the
bounded listing and the terminal sanitizer; every entry inherits Read, and Edit
is off for the run. An unchecked file becomes one exact File Deny and an
unchecked folder becomes one Folder Deny under the ordinary root Allow;
rechecking restores inheritance, and one folder counts once.

The accepted policy passes as one session-lifetime `ReadPolicy` through the TUI
worker into `compose_session`. The scoped session opens the launch folder once,
binds the handle-bound `read`, `workspace.list`, and `workspace.search` tools
to clones of that handle and the policy, and registers those three workspace
tools plus the opt-in `outside.request` and `outside.read` tools. The
outside path prompt and one-time Read are described below. The handle-bound
adapters and their cap/winx/windows-sys dependencies are now Windows production
code; ADR 0041 permits only the exact audited Windows-only unsafe-waiver
files. The scoped composition starts with fresh history and built-in read-only
guidance and omits workspace skill bodies, context scanning, module
declarations/feeds, and replay content. An applied profile that requests
`replay = true` is refused before a credential is resolved or a provider is
constructed; `record-replay` alone remains disabled for the run. Profile
capability narrowing and protected paths still apply. `/rebuild` is refused in
a scoped session, and `/reload` cannot add the omitted surfaces; the path rules
live in memory for the run. The `/modules` display path and the UI
panels/preview omit workspace, module-status, and checkpoint feeds in a scoped
session, and a denied entry is omitted from search matches and from the skipped
count. The picker renders the file list and footer in separate areas, clips each
displayed label to one non-wrapping row, and scrolls from the file area's
height; a 40-file, 80×24 view with five long filenames showed the last selected
file unchecked with the complete controls, and a 46×24, one-file view with a
truncated listing showed the wrapped deny explanation, all four controls, and
the full truncation warning. At 46×13 and 46×16, a reserved selected-file row
kept `[x] only.txt` and `[ ] only.txt` visible before and after Space, with the
46×16 case also showing the full Read-allowed warning. At 80×9 the selected row
and controls stayed visible across Space. At 60×11 a truncated listing kept the
checkbox, shortened warning, and controls visible; at 60×9 the picker showed a
resize hint, ignored Space/Enter until enlarged, then restored the same
selection. At 46×24 a file and folder sharing 38 ASCII cells plus ❤️ rendered
distinctly, and toggling left the unchecked folder row ending in `/` while the
checked file did not. The "read scope active:
N item(s) denied; Edit off for this run" notice appears only after composition
accepts the scope. A non-Windows or non-TTY `--permissions` invocation (stdin
or stdout redirected) refuses; it never falls back to an unrestricted session.
Host-user commands such as `/undo` and `/ui-*` remain user operations outside
model authority; the scoped session gives the model no write, edit, delete, or
undo tool.

Observed on Windows x86-64: the production picker listed `private.txt`,
`public.txt`, `private/`, and `private-notes/`; it left `private.txt` and
`private/` unchecked and kept `private-notes/` checked. The scoped session
denied `read private.txt`, `read private/secret.txt`, and `read
private/late.txt` with the Host file-policy reason, where `private/late.txt` was
created after the folder policy was built. It allowed `public.txt` and
`private-notes/note.txt`, omitted `private/` and `private.txt` from the root
listing, and returned search matches only for `private-notes/note.txt` and
`public.txt`. The follow-up request carried the typed successful `c2` public
content and `c6` sibling content. The private-file, folder-child, late-child,
and selected Skill markers appeared in no captured provider message or system
text.

Observed on Windows x86-64: the composed scoped session prepared one external
file through the trusted path resolver; the approval preview rendered the
requesting tool, full verified target, `Operation: Read`, and `Scope: Once`;
one approved call read the held file once, and a second call with the spent
identifier was denied without another prompt or read. A second composed case
denied the approval and settled the prepared request with zero content reads.
The path exchange delivered a trusted path to the blocked hook and a blank
delivery cancelled it; the TUI event pump diverted the path request to trusted
input instead of the transcript or a provider answer. Path input is a private
edit mode: typing or pasting never navigates prompt history or opens the slash
palette, and a queued chat prompt or a due status refresh waits until the path
or approval settles (the due-refresh wait is pinned with a controlled clock).
`outside.request` accepts exactly `{}`; malformed input and a request while a
file is already prepared are refused before the path chooser opens (zero
resolver calls). The scoped composition exposed exactly the three workspace
read tools plus the two outside tools, no context, module, or replay surface,
the active-scope notice, and a refused `/rebuild`; it applied a
`skills = ["alpha"]` profile while omitting the skill body, drove the picker's
denied and allowed reads through the composed registry with a scripted
provider, and refused an applied `replay = true` profile before entering the
session callback. The Esc key maps to cancel before a policy is returned.

Observed on Windows x86-64 through the real `siralos --permissions` binary in
a 60×11 ConPTY (`winpty`) with a local scripted OpenAI-compatible provider and
disposable files: after the picker applied, a prompt produced the trusted path
request; typing the disposable `C:\Users\user\siralos-mt\` file named
`meeting` + `@` + `team.txt` and Enter painted the approval immediately. The
complete decision showed `Tool: outside.read`, the full verified `\\?\` target
containing the same joined filename (the `@` preserved), `Operation: Read`,
`Scope: Once`, and `Size: 22 bytes`, with no resize hint at 60×11. The path
never became a chat echo or transcript line and appeared in no captured
provider request. `y` approved; one call returned `outside meeting notes`, the
second call with the spent identifier was denied without another prompt or
read, and the model finished. A second run sent Esc at the popup: the
transcript recorded `Denied.` and both calls were denied with zero content
reads. The workspace
`Cargo.lock` was unchanged and the harness lock moved its cap crates to the
pinned 4.0.2 set. Phase 2a stays open; live explorer controls, outside-folder
edits, broader grants, revocation, and persisted rules remain later slices.

Observed on Windows x86-64 at 80×24 through the real binaries and the same
local scripted provider: while a prompt was waiting on the model, typing
`follow-up draft` before an outside-file request arrived left that draft in the
input. The path prompt showed an empty private field; the path went only to the
pending request, and declining with Esc restored `follow-up draft` for editing.
Appending ` edited` submitted exactly `follow-up draft edited`; the path
appeared in no transcript echo, chat history, or provider request. A second run
opened the ordinary CLI, proposed a ten-line `write` to `notes.txt`, and at
80×24 the approval showed `path: notes.txt` and all ten content lines without a
resize hint. Declining left `notes.txt` absent and recorded no approval. The
approval layout tries the historical 60% frame first and expands within the
terminal only when the complete decision does not fit; the compact 60×11
outside-read frame still shows the full verified target. Focused tests pin the
draft save/restore across Enter, blank cancellation, and Esc, the working clock
and reasoning anchor surviving a path wait, and the expanded ten-line frame.

Observed on Windows x86-64 in the real `siralos --permissions` session at 80×24
with the local scripted provider and disposable `private.txt`/`public.txt`:
after reading `PRIVATE-MARKER-7F3A` from `private.txt`, reopening
`/permissions` and pressing Esc or Enter with no changes returned to the same
conversation; the next provider requests still carried the earlier `c1` tool
result and the private marker. A third reopen unchecked `private.txt`; the
picker showed the fresh-conversation warning before Enter, and applying
replaced the worker. The new conversation denied `private.txt` with the Host
read-policy reason, read `public.txt` successfully (`PUBLIC-MARKER-91BC`), and
its captured provider requests contained neither the old private marker nor
`c1`; no `/permissions` command reached the provider. Reopening the picker again
showed `[ ] private.txt` and `[x] public.txt`. Focused tests pin policy seeding
and change-only merging (an omitted denial survives a bounded listing), the
warning and session controls, and the fresh-conversation reset. The reopened
picker is session-local and only opens between completed turns; a changed rule
set replaces the worker and starts a fresh model conversation.

Observed again on Windows x86-64 with harmless chat lines queued behind
`/permissions`: Esc and unchanged Enter preserved the queue, and the provider
received `queued esc` and `queued enter` after each picker returned. A changed
Apply cleared one queued line, printed `Cancelled 1 queued submission(s) from
the previous conversation`, and the replacement provider received nothing until
`after apply` was submitted; that request carried neither the old private
marker, `c1`, nor the cancelled line. At 60×11, after Space the selected
`[ ] private.txt` row, shortened fresh-conversation warning, and
`Enter apply`/`Esc return` controls all remained visible; after applying and
reopening, `[ ] private.txt` and `[x] public.txt` were visible. Small policy
fixtures refuse an exact-file denial whose target is now a directory and two
visible names that fold to one Host policy key, keeping the active policy; the
missing-root listing failure is pinned by a focused test and caught locally for
retry (no live retry run). The shared palette entry now reads
`Read rules: Windows --permissions` inside the fixed palette width and is
pinned by a render test.

Observed in the real 60×11 `siralos --permissions` session with disposable
`src/private.txt` and `src/public.txt`: Right opened `src/`, Space unchecked
`private.txt`, Left returned to the root, and Right reopened `src/` with
`[ ] private.txt` still set. Applying announced one denied item. A provider
request for both files received the Host read-policy denial for
`src/private.txt` and `PUBLIC-MARKER-NESTED-51D2` from `src/public.txt`; no
private content reached the provider. Reopening `/permissions` and opening
`src/` again showed `[ ] private.txt` and `[x] public.txt`. The directory row,
warning and Apply/Esc controls remained visible at 60×11; deep directory labels
are bounded to one row with the leaf preserved. Focused tests pin nested pre-run
and session policy merging, unvisited-rule retention, unreadable folders, the
root boundary, and a failed folder open's local notice. The queue helper is
gated to Windows/test builds.

Observed in the real Windows `--permissions` session at 80×24 with
`src/private.txt` denied and `src/public.txt` allowed: after the provider read
both, `/context` reported `Workspace content sources (last projected request):`
and listed only `src/public.txt`. The captured provider request agreed: its
`c1` result was the Host denial for `src/private.txt`, while `c2` carried the
public content. Changing `src/public.txt` to denied replaced the worker;
`/context` in the fresh conversation reported the empty source state and no old
path, and the provider request count stayed at two. Focused tests pin distinct
successful `read` paths only, the pre-request empty state, blocked-projection
labelling, and the bounded source list.

Observed again in the real Windows `--permissions` session at 80×24 over
disposable `src/private.txt` and `src/public.txt` sharing
`CONTEXTSEARCHTERM`: a `workspace.search` turn made `/context` list
`src/public.txt` once, and the captured provider request's `c1` result carried
exactly that match; the denied file never appeared. Reading
`src/public.txt` afterward still yielded one entry, and a names-only
`workspace.list` of `src` added none. Focused tests pin search-match paths with
non-empty text, deduplication against a later direct read, ignored names-only
listings, and the existing validation, sanitization, and display bounds.

Moved the ICM `phase_contract` module and its seven tests from `siralos-core`
into the harness's internal `context` module. The `icm.phase-contract` replay
caller imports `crate::context::phase_contract`, which reuses the existing core
`ContextError` and `siralos_core::identity` types (`ArtifactDigest`,
`CanonicalValue`, `compute_artifact_digest`). `siralos-core::context` no longer
declares or re-exports it, and the harness keeps the module internal.

Moved the ICM artifact-dependency, staleness, and provenance modules and their
ten tests from `siralos-core` into the same internal harness `context` module.
The `icm.dependency-manifests` replay caller imports
`crate::context::artifacts`, `crate::context::staleness`, and
`crate::context::provenance`; those modules reuse the core identity,
determinism, and `ContextError` types. Context controls remain in
`siralos-core::context`. All replay modules stay internal to the harness, and
the pinned corpus and oracle records are unchanged. This move removes
**1,078 net lines from product core** (1,087 deletions, 9 additions); with the
earlier phase-contract move the two-move total is 2,279 net.

Implemented on-demand selected skills. An approved ordinary profile now
advertises eligible selected names in deterministic order; unknown selected
names remain a bounded startup diagnostic. Ordinary prompts carry no skill
body, and no selection skips the catalog. `/skill <name> <task>`
is shared by the TUI, `--stdio`, and `--print`: it resolves only an approved
selected name, loads one body through the bounded reader and digest binding,
and projects it as untrusted guidance for that turn and its tool rounds,
restoring names-only guidance afterward. Credential redaction, delimiter
escaping, and scoped-session exclusion are preserved. The user-facing usage
and the Decision 56 record note the deliberate end of eager CLI body
projection; the pinned skill-resolution evidence is unchanged. Observed with
two distinct 4 KiB skills: an unrelated prompt carried neither body, invoking
alpha carried only alpha across its tool round, and the next ordinary turn
returned to names-only. System-message bytes were 1,648 names-only, 5,928 with
alpha, and 1,648 afterward, with identical tool definitions.

Closed the on-demand skill review. The final catalog text, the invoked skill
title, and name-bearing diagnostics now pass through the active credential
redactor; raw identifiers remain the lookup keys. The shared parser now
distinguishes ordinary input, a complete `/skill <name> <task>` invocation,
and an incomplete `/skill` command. `/skill` and `/skill alpha` render local
usage with zero provider calls in the TUI, `--stdio`, and `--print`, and
`--print --json` returns a structured failure record with a non-zero exit.
The one-turn skill body is contextual, so the stable fingerprint stays
constant before, during, and after invocation. Focused tests pin redaction,
the three parser outcomes, local usage, the JSON failure record, and the
fingerprint.

Fixed Phase 5 request budgeting. The projector's estimator now counts the
serialized successful tool output the provider receives, and reduction keeps
the active turn and its tool results first, then the newest complete earlier
turns that stay below the inclusive hard threshold, emitted chronologically
with call/result pairs intact. A turn that would land exactly on the working
maximum is skipped rather than kept, and an older smaller turn is still
considered behind it. An active turn at or over the limit is left to the
existing hard-limit failure. A real `--stdio` capture with four distinct
47,000-byte reads showed the baseline fourth follow-up at 195,110 request
bytes / 190,469 content bytes, 1,213 estimated tokens, retaining `read-1`
through `read-4`; after the fix the same follow-up was 100,086 request bytes /
96,031 content bytes, 24,771 estimated tokens, retaining `read-3` and `read-4`
with the fourth file still present and older turns dropped. `/context`
reflected the retained 24,771 estimate. The deliberate
`context-projection.estimate`, `.trim`, and `.pipeline` changes are recorded
as post-freeze supersessions (reason and decision disclosed by the harness);
the historical oracle is untouched.

Closed the CLI review. A successful live credential change now re-renders the
cached names-only skill catalog from the retained raw eligible identifiers
with the new redactor, and a refresh failure revokes live authority; the
ordinary turn, the next `/skill` turn, and the post-turn restoration all read
that one cache. `--print` recognises the reserved `/skill` command after
leading whitespace while every ordinary prompt keeps its exact bytes, and
`--json` keeps stdout to one record with startup notices on stderr. Observed
against the real binary with a profile that emits a notice:
`--print "  /skill alpha" --json` exited 1 and printed exactly one parseable
record with an empty answer, `toolRounds: 0`, and the usage failure, with no
provider call.

Finished the everyday context inspector. Ordinary TUI, `--stdio`, and scoped
sessions now share the same `/context` bytes: the workspace content sources
plus a truthful history-reduction counter from `LastProjection.dropped_items`.
Dropped items are labelled as earlier items removed from the last projected
request; the existing relative-path bounds and blocked-request wording are
unchanged. The unused `project_with_policy` and its private duplicate
`project_tool_result_cached` are removed from the core projection module; the
workspace application and the replay harness both call
`ProjectionService::project`. A repeated real `--stdio` capture with four
distinct 47,000-byte reads retained `read-3` and `read-4` in the fourth
follow-up, the request's two paths matched the inspector's source list,
`/context` reported eight earlier items dropped at 24,771 estimated tokens,
and a second session proved that a genuinely oversized active turn (three
47,000-byte reads in one turn) blocks with the hard-limit message while the
following small turn still completes. The credential-resolution adapter tests
now pick a bounded host environment variable instead of `PATH`, whose length
on this host exceeds the 4096-byte credential bound under the npm gate.

**Phase 5 history-continuity acceptance (Windows, 2026-11-25).** A real
`--stdio` session against a loopback OpenAI-compatible provider started with
the user decision `EARLY-DECISION: function zeta_key returns 4242`, then made
five ordinary exact reads of distinct real Rust source files (66,059-82,165
bytes) followed by a decision check. Twelve provider requests were captured.
The first request was 5,200 bytes; read-phase requests 2-10 were 72,926-74,979
bytes; the final decision request was 75,118 bytes and the restated-remedy
request 75,320 bytes. Per-request bytes 1-12 were 5,200; 72,926; 73,033;
73,899; 74,006; 74,840; 74,947; 72,974; 73,081; 74,979; 75,118; 75,320.
Trimming first occurred on request 4 (the second read's result): request 3
retained complete turn 1 (the decision plus read 1) and active turn 2; request
4 dropped turn 1 and every earlier turn, keeping only active turn 2. Later
read starts retained one complete prior turn each (request 5 turn 2, request 7
turn 3, request 9 turn 4); the decision request (11) retained turn 5 but not
turn 1. Request size is not continuity evidence: the first trim's body rose
from 73,033 to 73,899 bytes because the newly retained src2 result was larger
than the dropped turn-1 content (the src1 result and its surrounding
messages). All twelve requests kept every tool call
paired with its matching tool result; no orphan call or result appeared. The
final decision request contained no `EARLY-DECISION` text, and the scripted
provider (which answers from the captured request) returned `MISSING: early
decision not in request`. Restating the decision in the next active prompt
produced a request that retained the restated text and the provider returned
`RETAINED: zeta_key returns 4242`. This is a concrete continuity failure under
the current budget; the smallest user-invoked remedy is restating the decision
in the active turn, and the restatement was verified. The read tool's bounded output means this proves
request-level history continuity for a read-driven coding task, not full-file
readback or code-generation continuity. No compaction implementation is added
in this slice; the result is recorded so compaction can be a separate scope
decision. Linux remains deferred.

Removed the duplicated reload decision from the `--stdio` dispatcher. Both
frontends now call the same session-owned `SessionComposition::reload`, which
validates the approved profile, applies the live route, refreshes the
selected-skill catalog, or revokes authority; only input and approval
ownership stay in the stdio loop. A real `--stdio` run cleared an approved
test credential mid-session (`applied: credential cleared (live, no restart)`)
and then matched a fresh session on the same final profile byte-for-byte for
the ordinary turn, the `/skill alpha` turn, and the ordinary turn after it,
including tool schemas. `apply_reloaded_config`, `reload_report_from_load`,
`reload_authority_is_revalidated`, and `non_live_state_digest` no longer
appear in the stdio module at all (a source guard pins it).

Fixed the two remaining context-correctness issues. The reducer fast path is
now strict (`original_tokens < max_tokens`), so a transcript exactly at the
inclusive hard threshold still drops earlier history: at a 30-token cap with
20 + 10 the earlier turn goes and the active turn stays; an active turn at or
over the cap still refuses. The inspector's blocked reduction line uses
neutral "not sent" wording instead of asserting which component exhausted the
budget, and the `Pinned`/`Frozen` control digest now binds the complete claim
(status, sources, and reduction), with a stale frozen snapshot rendering just
its refusal.

Retired the graph-backed diagnostics from live product sessions. The optional
pane, `/context`, and the footer all read `LastProjection`: the pane shows the
shared inspector text (estimated input against the working budget, retained
relative sources, dropped history items, blocked means not sent, and the
honest uncomputed state), and the footer `ctx N%` is the same rounded
estimate/working ratio the inspector prints. Composition no longer scans the
workspace graph, registers hidden context tools, or drives a per-turn demand
tick; the approved-profile opt-in now only reveals the pane and the default
layout is untouched. The pinned graph subjects and benchmark remain in the
developer harness, with legacy counter/ring/activity fields kept solely for
those pinned frames. A real `--stdio` pair with the opt-in off and on
produced identical provider messages and tool schemas (the pane is the only
visible difference), and a fresh Windows capture of the four 47,000-byte
reads again kept `read-3`/`read-4`, named the same two files with eight
dropped earlier items at 24,771 tokens, and agreed with the footer's pressure
percentage. The only product-facing snapshot change is the candidate-authored
`tui-render.shell-basic` footer round (`ctx 37%` -> `ctx 38%`, now rounded
like `/context`); its expectation record was refreshed and the frozen oracle
was not touched.

Closed the optional context display and physically retired the graph family.
The pane follows the same Live/Pinned/Frozen decision `/context` applies to
the complete claim: a stale frozen profile shows only its refusal and
suppresses filenames, counts, and the footer percentage; a stale pinned
profile stays usable and is labelled `Stale (pinned profile)`. The 38-column
pane now leads with the estimate and budget, prints `Pressure: hard (not
sent)` so the blocked fact survives truncation, and prints the dropped count
as `Dropped: N earlier items`; rendered-cell tests at 80x24 cover live,
pinned-stale, frozen-refused, blocked, uncomputed, and off. The default
layout and all Live output are unchanged. The retired family (core
`context_graph`, `context_metrics`, `context_representation`, and the
`context_scheduler` directory; adapters `context_scan`, `context_session`,
`tool::context`, and `tool::context_events`) was moved into the harness's
archived context module for pinned replay, with the harness supplying the
historical pane lines and the legacy footer mapping; the product keeps the
live projector, profile controls, explicit workspace tools, and shared
filesystem checks. The harness later retired that archived family, its pinned
graph subjects, and its benchmark; `tui-render` now renders its ring from the
fixture's `now`/`events`, and the live projection/controls paths remain. `format_context_audit` and the legacy pane helpers were
deleted with their own tests. ARCHITECTURE.md and the profile
`context_system` comments now describe the pane-only opt-in.

Finished the Phase 5 footer fix. The worker now republishes the footer
snapshot whenever the current projection's context use changes
(`WorkerSession::context_use`), event-driven and deduplicated, so the pane and
footer always describe the same `LastProjection` during a turn, including a
provider response that is still streaming. A stale Pinned claim keeps its
percentage with a visible `(stale)` label even when the pane is closed; a
refused Frozen claim suppresses the footer percentage entirely. Observed with
a local provider holding its second response open: before release the pane
read `Context 1131/32768 tok (3%)` / `Pressure: normal` and the footer read
`ctx 3%`; after release `/context` reported 1192 tokens at normal (4%) and the
footer agreed at `ctx 4%`.

Made `/permissions` work from the ordinary Windows TUI. The command now opens
the same picker the `--permissions` entry uses, seeded allow-all, with the
explanation `Applying starts a fresh Read-only conversation.` and `Edit and
commands are off.` before Apply; Esc returns to the existing conversation,
and an explicit Apply enters scoped mode even when every entry is checked.
Reopening `/permissions` inside an already scoped session keeps the existing
unchanged-Apply behavior (no worker replacement). Observed in a disposable
folder with plain `siralos`: denying `private.txt` and applying produced the
fresh-conversation banner and the `read scope active: 1 item(s) denied; Edit
off` notice; the first post-apply provider request carried only `read
private.txt` (no earlier `hello old` prompt or answer), the private read was
denied with `Path is denied by the Host read policy.`, and the public read
succeeded with `PUBLIC-MARKER` content. `--permissions` still starts directly
at the picker, and the outside-file Read approval popup is unchanged.

Closed the Phase 5 review findings. Applying `/permissions` in an approved
replay profile now asks the worker whether a scoped replacement is possible
before the picker opens, before any queued prompt is cancelled, and before the
current worker is stopped; the replay incompatibility is rendered locally as
`permissions: not applied: this approved replay profile cannot start a
Read-only scoped session; the current session is unchanged and /context still
answers`, and the same session remains usable. Scoped replay itself stays
unavailable. Verified in a plain 80x24 Windows TUI with an approved
`replay = true` profile: the refusal appeared, the process stayed alive, and
`/context` then answered `Context projection: not yet computed` plus the
workspace-source and history-reduction lines. The in-session picker copy now
states both branches (`Enter applies changes in a fresh Read-only conversation;
unchanged keeps this conversation.`), and the old `--permissions`-only
guidance was replaced in the palette catalog, stdio refusal, non-Windows
refusal, CLI help, and `SECURITY.md`. The footer now keeps both notes when a
blocked and stale projection coincide: `ctx N% (not sent, stale)`.

Added the mixed Read checkbox. A folder's row is derived from the effective
Host policy using the existing component-aware path comparison: an allowed
folder with a denied descendant renders `[-]`, a denied folder with an allowed
child also renders `[-]`, and uniformly allowed or denied folders keep `[x]` /
`[ ]`. Only explicit rules are inspected (no recursive filesystem scan); mixed
folders remain navigable, Space still toggles only the selected row, and
explicit child exceptions are preserved. Observed in a plain 80x24 Windows
TUI: `/permissions` showed
`[x] src/`, expanding `src/` showed `[x] private.txt` / `[x] public.txt`,
denying `private.txt` and going up rendered `[-] src/`; re-enabling it
restored `[x] src/`; denying it again and applying produced `read scope
active: 1 item(s) denied`, and reopening `/permissions` kept `[-] src/` with
`[ ] private.txt` / `[x] public.txt` inside. The scoped reads then returned
`Path is denied by the Host read policy.` for `src/private.txt` and
`PUBLIC-MARKER` content for `src/public.txt`; the captured provider requests
show `c1` denied and `c2` successful in the fresh conversation.

Corrected the Phase 6 Read preview. The picker now tracks only explicit Space
toggles: merely visiting a directory records no choice. `refresh_visible`
derives every visible checkbox, `[-]` marker, and folder-navigation decision
from the exact policy Apply would install (`policy()` for the pre-run picker,
`policy_from_changes` for an in-session reopen). `folder_is_mixed` scans only
that policy's explicit rules, so visited children can no longer keep a denied
parent mixed: a uniform folder denial renders `[ ]`. `drop_redundant` composes
the policy without the toggled row and removes the toggle when it changes no
decision, preserving unchanged-Apply. Existing explicit child rules survive
composition, and `denied_rule_count` counts only Deny rules so an allow
exception is not reported as a denial. Regression
`visiting_children_does_not_make_a_denied_parent_mixed` fails on the previous
tree and passes here; `toggling_a_row_back_leaves_no_explicit_change` covers
the redundant-rule removal.

Observed at 80x24 through both plain `siralos` → `/permissions` and direct
`--permissions` (four runs). Workflow 1: browsing `src/private.txt` and
`src/public.txt`, going up, and unchecking `src/` rendered `[ ] src/` before
Apply and after reopening; Apply reported `1 item(s) denied`, and both scoped
reads returned `Path is denied by the Host read policy.`. Workflow 2: denying
only `private.txt` rendered `[-] src/`; Apply left `private.txt` denied and
`public.txt` successful with `PUBLIC-MARKER` content; reopening kept
`[-] src/` with `[ ] private.txt` / `[x] public.txt`, and re-enabling
`private.txt` restored `[x] src/`. The displayed checkboxes and mixed markers
matched the Host decisions in every run.

**Phase 2a/6 slice (Windows, 2026-11-24): active Read cancellation and scoped
Read denial.** The original gap was a detached blocking reader:
`StreamingTurn::next` checked cancellation only between reads, so a held
response stayed open after the turn reported the cancel. The generic
completions transport is now an async body on a current-thread Tokio runtime
owned by the streaming turn, so dropping the response and its runtime on
cancellation ends the HTTP response instead of leaving a detached reader
blocked on the socket. The
worker's shared `CancelFlag` reaches `StreamingTurn` as an owned read-only
signal through `ModelProvider::open_stream_with_cancel_flag`,
`ResponseMachine`, and `open_provider_turn`; the read waits in 50 ms slices,
re-checks cancellation after each data or EOF return before accepting new
completion data, and preserves a completion the assembler already accepted.
The 60-second response-read timeouts, the 10-second connect timeout, the SSE
assembler, and replay recording are retained. A provider-wired regression
drives `GenericProvider::open_stream_with_cancel_flag` into a turn whose
response is held open for 2 seconds while cancelling from another thread, and
its loopback peer watches for the client's EOF: the call returns `Cancelled`
within the one-second bound and the peer observes the client close **before**
the fixture releases the response. For that generic streaming path,
active-turn Ctrl+C settles the turn without exiting; an idle Ctrl+C still
exits. The typed OpenAI/Anthropic buffered paths retain their transport
timeout; this slice does not claim cross-provider cancellation. Observed in a
plain 80x24 Windows TUI against a loopback SSE fixture: the first Read
succeeded, the follow-up sent `HELD-FRAGMENT` and held the response open; Ctrl+C
produced `Response cancelled.` while the fixture still held it and the fixture
observed the client-side EOF before release; `/permissions` opened, denying
`note.txt` and Apply produced `Read permissions applied: 1 item(s) denied`; the
old response was released; the next turn produced `FINAL-ANSWER`. Request 2
(the held follow-up) carried the private marker and `old-read-1`; post-Apply
requests 3 and 4 carried neither, and request 4 carried `new-read-2` and
`Path is denied by the Host read policy.` The retired graph analysis is
labelled historical in the audit. Full gate: **1,730 passed, 5 ignored, 0
failed**; differential **304/304**, four platform skips, one informational;
reachability **55/189**. Linux verification remains deferred.

Fixed Read inheritance composition (`a6087db`). `compose_policy` now removes a
touched path's old exact rule, compares the requested decision against
inheritance from the remaining and pending parent rules, and adds an exact
exception only when the two differ. Rechecking a denied child while its parent
allows Read therefore leaves no stale exact Allow that could override a later
parent denial, while a genuine explicit Allow under a denied parent is still
installed. Observed in the plain 80x24 Windows TUI across three separate
Applies: deny `src/private.txt`, recheck it while `src/` allows Read, then deny
`src/`. At the end `src/` rendered `[ ]` and both scoped reads returned
`Path is denied by the Host read policy.`. A separate run rechecked
`src/private.txt` and denied `src/` in one picker: the preview rendered
`[-] src/`, applying kept the explicit Allow (`PRIVATE-MARKER` content was
read), and `src/public.txt` remained denied. The regression
`rechecking_a_child_before_denying_its_parent_stays_inherited` fails on the
previous composition and passes here.

> **Withdrawn 2026-11-28 (ADR 0043 slice (c)).** The Sandbox Runtime and this
> proof were deleted together: the test no longer exists in this tree, the
> runtime is gone, and the proof was never executed from this tree — its live
> result was always `unknown`. The record below is kept as history; the dated
> withdrawal note lives in `tests/domain-conformance/README.md`.

Implemented the Phase 2b developer-only Linux x86-64 build proof. The opt-in
`live_phase_2b_linux_build_proof` test stages the guest source, `Cargo.lock`,
and production WIT; vendors the locked dependencies before the sandbox; gives
the supervisor disjoint read-only input and writable output roots (plus the
pinned toolchain sysroot and declared system read roots) and a fixed
Host-supplied Cargo environment through `run_srt_with_env`; then runs
`cargo build --locked --offline --release --target wasm32-wasip2
--manifest-path repo/tests/domain-conformance/guest/Cargo.toml`. It checks a
fresh artifact, an unchanged input digest, a denied write to a disposable
input, and a denied read of an undeclared fixture file. The network check is
one direct TCP connect, not an HTTP fetch: a host control proves the resolved
Node binary and script reach a disposable listener, then the confined run must
print `DENIED`. Node is resolved from the host `PATH` before the controlled
environment replaces it, granted through an explicit read root, and passed to
the pinned srt launcher and probe by absolute path. Missing Node, supervisor
errors, and inconclusive output fail the selected proof. The existing live
timeout/cancel rows remain the supervisor coverage; the proof does not
duplicate them. The test is `#[ignore]`d and Linux x86-64 only, selected with
`cargo test --locked -p siralos-adapters --lib
live_phase_2b_linux_build_proof -- --ignored --nocapture` under
`SIRALOS_PROVE_SRT=1`, `srt@0.0.70`, the `wasm32-wasip2` target, Node.js, and a
cargo registry for the pre-run vendor step. The Linux CI install and proof
steps are deferred: they run only on a manual `workflow_dispatch` with
`phase2b_live=true` (default false), so normal push/PR jobs keep their existing
checks. The product build route remains unavailable until this proof passes
live; the plugin API and package format stay deferred to Phase 3. Read
inheritance remains `a6087db`; this Phase 2b proof is the companion commit in
this slice.

**Live Linux result: deferred and unknown; the proof did not run on this
host.** No Linux
x86-64 runner is available (no WSL distribution, no container runtime, and the
configured remote host is unreachable), so there is no exit status, artifact
digest, `PROVEN` line, or artifact claim. The selected test count is one
(`live_phase_2b_linux_build_proof`); executed here: zero. Exit status, host
control, confined TCP outcome, and artifact SHA-256 are all unknown. What did
run here: the Windows `npm run check` gate (including the portable
`phase_2b_proof_inputs_are_pinned` input/toolchain check; the offline locked
build, not a lockfile substring, verifies the dependency lock) and a
Linux-target `cargo check --tests` and clippy with warnings denied for
`siralos-adapters` (type-check only under a local cross-compiler shim, not
execution evidence). The live criteria
remain unverified: artifact produced, input digests unchanged, input-write
denial, undeclared-file read denial, host-control reachability, confined TCP
denial, and the build under the supervisor. The existing Linux-target
`needless_return` in `module/host.rs` was fixed (same identity comparison) so
the deferred CI steps are reachable; neither was triggered from this host.
Non-Linux hosts record the unrun state through
`phase_2b_live_build_proof_is_unrun_unknown_on_this_platform`.

Started the reference plugin parser and its developer-only Windows component
invocation proof. `examples/rust-source-outline` is a standalone package with
its own checked-in lockfile (`syn 2.0.119`, `wit-bindgen 0.55.0`). The parser
now skips macro invocations without their own declaration identifier while
keeping named `macro_rules!` definitions; a focused test proves 129 `include!`
calls cannot crowd out one real function. The parser accepts source text,
returns top-level names/kinds in source order, bounds input to 128 KiB and
output to 128 entries with an explicit truncation flag, and returns a typed
error for invalid Rust; it performs no filesystem access. An example-local,
versioned WIT package (`siralos:rust-source-outline@0.1.0`) exports the same
result as typed declarations/kinds, truncation, or a typed error.

Build command:

```text
cargo build --locked --manifest-path examples/rust-source-outline/Cargo.toml \
  --release --target wasm32-wasip2
```

Artifact: `examples/rust-source-outline/target/wasm32-wasip2/release/siralos_rust_source_outline.wasm`,
SHA-256 `6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce`.

Opt-in adapter test command:

```text
cargo test --locked -p siralos-adapters --test rust_source_outline_component \
  -- --ignored --nocapture
```

The test loads the artifact with an empty WASI context and explicit
64 MiB memory and 100,000,000 fuel bounds. Observed on Windows: the real
`crates/siralos-core/src/lib.rs` returned 27 `Module` declarations in order
(`composition` through `workspace`); malformed `fn broken( {` returned
`InvalidRust("cannot parse string into token stream")`; a 129-function fixture
returned `truncated=true` with 128 entries (`f0` through `f127`). The package's
locked tests pass (7 tests). This is a developer-only component invocation
proof: product Wasm interface/activation, Linux build containment, and
controlled build enforcement remain deferred; Windows developer-build
repeatability under the exercised inputs is recorded below. The CI deferral is
`c5c531b`; this proof is the companion commit in this slice.

**Windows developer-build repeatability for the Rust outline plugin
(2026-11-25).** The reference `examples/rust-source-outline` package was built
twice from fresh source directories containing only `Cargo.toml`,
`Cargo.lock`, `src/`, and `wit/`, each with a fresh target directory. Both
builds used Rust 1.97.1
(`rustup run 1.97.1-x86_64-pc-windows-gnu`) with `--locked --offline --release
--target wasm32-wasip2`, explicit `--manifest-path` and `--target-dir`, and
produced a byte-identical 889,818-byte artifact.

```text
rustup run 1.97.1-x86_64-pc-windows-gnu cargo build --locked --offline \
  --release --target wasm32-wasip2 \
  --manifest-path <copy>\Cargo.toml --target-dir <copy>\target
cargo test --locked -p siralos-adapters --test rust_source_outline_component \
  -- --ignored --nocapture
```

| Build  | Artifact SHA-256                                                   |
| ------ | ------------------------------------------------------------------ |
| case-a | `6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce` |
| case-b | `6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce` |

Both hashes were equal and matched the previously recorded in-tree artifact
digest. The ignored component test loaded one rebuilt copy (copied to its
fixed in-tree path and hash-verified) and passed: `1 passed; 0 failed`,
artifact digest
`6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce`, 23
`Module` declarations in order (`composition` through `workspace`; the earlier
proof recorded 27 against the then-current tree),
`InvalidRust("cannot parse string into token stream")` for `fn broken( {`,
and `truncated=true` with 128 declarations (`f0` through `f127`) for a
129-function fixture. The full working recipe, observed commands, and input
digests are in
[examples/rust-source-outline/REBUILD.md](examples/rust-source-outline/REBUILD.md).
This is **Windows developer-build repeatability under the exercised inputs**;
the dependency cache and host remain developer-controlled, and controlled
build enforcement remains pending. Linux remains deferred.

**Windows vendored package proof (2026-11-26).** The reference
`examples/rust-source-outline` package now documents a vendored-dependency
recipe in
[examples/rust-source-outline/REBUILD.md](examples/rust-source-outline/REBUILD.md).
Verified is the Windows offline dependency source and two-root release
repeatability under the pinned toolchain. The run verified 36 locked registry
crates, 2,535 file digests and no unlisted files, with the same relative vendor
config and an initially empty isolated `CARGO_HOME` per root. Two offline
locked releases with a stable `/build` source remap were both 888,410 bytes and
SHA-256
`bb0e9c62aac8b57816bdcf2a398084b0de79966a657e556ffb8ae74bb78db1a7`, and
`fc.exe /b` compared them equal. A control with the older registry-path remap
reproduced the preserved 889,818-byte known-good
`6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce`, so the
portable remap's different digest is expected. The current installed artifact
and approval stay as-is. Still pending are OS-enforced controlled build
verification, whole-host hermeticity, a production package format, and
Linux/macOS reproducibility. The independently checked proof summary is
`%TEMP%\siralos-rust-outline-vendor-47f38ba6d7654f5384b64da6ce62ed8e\proof-summary.txt`.
The reviewed helper runs the two-root staged build in that recipe. A Windows PowerShell 5.1 run from
another directory with the documented relative source and a fresh stage
containing a space produced 888,410 bytes and
`bb0e9c62aac8b57816bdcf2a398084b0de79966a657e556ffb8ae74bb78db1a7`.
The prior local-edit proof retained the exact `MAX_DECLARATIONS = 2` working
source and produced 888,409 bytes and
`de80025159c461f811bb5a798a86efa118a1c0e49385e899e9db67a8703fed04`.
The helper resolves relative paths against the current PowerShell location,
hashes with built-in `Get-FileHash`, and refuses a populated stage. Independent
checks rehashed both artifacts, and source and lock stayed intact. Library
dependencies are offline and OS-enforced build verification remains open. The
recipe is in
[examples/rust-source-outline/REBUILD.md](examples/rust-source-outline/REBUILD.md).

Registered a developer test-only `rust_outline` tool through the existing
coding loop. The tool is registered in a `ToolRegistry` with the existing
`workspace.read` capability and driven by `SiralosApplication` with a scripted
provider; it reads a workspace-relative path through the Windows handle-bound
reader under the active `ReadPolicy`, passes complete bounded text to the
example Wasm export, and returns declarations/kinds or a typed failure. The
read bound is 160 KiB characters; the parser's 128 KiB input bound remains
authoritative. A truncated read returns `OutputLimit` before guest invocation.
The normal component call keeps the existing 64 MiB memory and 100,000,000 fuel
bounds; one deliberate exhaustion case lowers fuel to 1 and returns a
resource-limit result without panicking.

Observed on Windows (`cargo test --locked -p siralos-adapters --lib
rust_outline_tool_proof -- --ignored --nocapture`, 1 passed):

- Allowed copy of `crates/siralos-cli/src/interactive/session.rs`: provider
  follow-up carried 9 declarations in order — `flush_record_replay` (function),
  `SessionSkills` (struct), `SessionComposition` (struct), `accumulate_usage`
  (function), `compose_session` (function), `compose_session_with_scope`
  (function), `compose_session_with_scope_for_test` (function),
  `compose_session_with_provider_for_test` (function),
  `compose_session_with_scope_inner` (function); `truncated=false`.
- Denied `private.rs`: `Denied("Path is denied by the Host read policy.")`,
  guest calls 0.
- Malformed `broken.rs`: `Failed("invalid Rust source: cannot parse string
into token stream")`, guest calls 1.
- Truncated `big.rs`: `OutputLimit("workspace read was truncated; rust_outline
requires the complete source")`, guest calls 0.
- Fuel exhaustion `small.rs`: `OutputLimit("rust_outline component resource
limit: wasm trap: all fuel consumed by WebAssembly")`, guest calls 1.

The example's `wit-bindgen` dependency is scoped to `target_arch = "wasm32"`
and its unsafe allowance is confined to the component module; the parser crate
keeps `unsafe_code = "deny"`. The proof tool itself is test-only; its invocation
and resource handling were promoted into the shared adapter described below.
The locked example tests pass (7 tests), and the existing component invocation
proof still passes (1 ignored test, artifact SHA-256
`6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce`).

Promoted the proof into one shared adapter and the first prebuilt plugin
startup path (its declaration-pin activation is superseded by the Host approval
correction below). `crates/siralos-adapters/src/tool/rust_outline.rs` (Windows
only) owns the model-facing `rust_outline` Tool: it selects at most one
`[modules.<id>]` declaration whose manifest ABI is exactly
`siralos:rust-source-outline@0.1.0`, requires the declaration's exact
`sha256:<hex>` digest pin, and re-verifies the component bytes through
`resolve_module_declaration` before compiling the component once for the
session. That slice treated the declaration digest pin as authorization: no
declaration, another ABI, a wrong pin, an omitted pin, a failed verification, or
a second outline declaration left the tool out of the Windows scoped session's
`ToolRegistry` (the rejection rows surface
`siralos: rust_outline selection rejected; tool omitted`). Reads stay on the
existing handle-bound reader under the active `ReadPolicy`, bounded at 128 Ki
UTF-16 units, with cancellation checked before file I/O and again before the
guest call; each call keeps the 64 MiB memory and 100,000,000 fuel bounds, and
Wasmtime traps are classified to `OutputLimit` for fuel/memory exhaustion and a
concise `Failed` otherwise.

Observed on Windows through the real `siralos --permissions` TUI with a local
scripted OpenAI-compatible provider (three runs, one per selection): the digest-
pinned selection exposed `rust_outline` in the provider schema (6 tools; `read`,
`workspace_list`, `workspace_search`, `outside_request`, `outside_read`,
`rust_outline`) and the `/tools` projection listed it as read-only; an allowed
`src/session.rs` call returned 9 declarations in source order
(`flush_record_replay`, `SessionSkills`, `SessionComposition`,
`accumulate_usage`, `compose_session`, `compose_session_with_scope`,
`compose_session_with_scope_for_test`,
`compose_session_with_provider_for_test`,
`compose_session_with_scope_inner`); a denied `src/private.txt` call returned
`Path is denied by the Host read policy.` with no guest call. A profile with no
module declaration exposed 5 tools and an unselected `hello` turn without
`rust_outline`, and a declaration pinning 64 zeroes exposed the same 5 tools
with the rejection notice and no `rust_outline`. At that commit, six adapter
selection tests covered absent declaration, pinned selection, wrong pin, omitted
pin, other ABI, and two outline declarations. The developer tool proof drove the
shared adapter and returned `Denied`/guest calls 0 for the denied file,
`Failed("invalid Rust source: cannot parse string into token stream")` for
malformed source, `OutputLimit` before guest invocation for a truncated read,
and `OutputLimit("rust_outline component exhausted its fuel budget")` with
guest calls 1 at 1 fuel; the Host approval correction below replaces those
error strings. The component invocation test remains the independent raw-ABI
proof and deliberately does not route through the model-facing adapter.
Linux remains deferred: the adapter module is `#[cfg(windows)]`, and the scoped
session route already refuses off Windows.

Corrected the activation authority: a workspace `[modules]` declaration is now
only the requested selection, never authorization. The canonical
`profileApproval` digest deliberately excludes modules, so the trusted user
configuration may carry one `moduleApproval` object with the exact tuple
`{ "id", "abi", "digest" }`; the digest accepts an optional lowercase
`sha256:` prefix and is stored normalized. Activation requires that tuple to
match the declared module id, `siralos:rust-source-outline@0.1.0`, and the
component's exact SHA-256 before the artifact is compiled or the tool is
advertised; a missing or mismatched approval leaves the tool out of the schema
with a distinct startup notice (`siralos: rust_outline requires Host approval;
tool omitted`, `siralos: rust_outline Host approval does not match; tool
omitted`). Activation also instantiates the guest once with the normal budget
to validate the actual typed `outline` export and its linkage (per-call code
still resolves the store-bound function), and the adapter now enforces the
128-declaration limit plus a 64 KiB serialized result bound pinned to the
Module Host default (`ModuleHostBounds::default().max_result_bytes`) by test.
Guest failures use short provider-safe strings (`invalid Rust source`,
`rust_outline resource limit`, `rust_outline failed`).

Observed on Windows through the real `siralos --permissions` TUI with the local
scripted provider (three runs, one per approval state): the matching Host
approval exposed `rust_outline` in the provider schema (6 tools) and the
allowed `src/session.rs` call returned 10 declarations in source order
(`flush_record_replay`, `SessionSkills`, `SessionComposition`,
`accumulate_usage`, `compose_session`, `compose_session_with_scope`,
`compose_session_with_scope_for_test`,
`compose_session_with_provider_for_test`, `approved_outline_tool`,
`compose_session_with_scope_inner`), while `src/private.txt` returned
`Path is denied by the Host read policy.`; the same profile without
`moduleApproval` exposed 5 tools with `siralos: rust_outline requires Host
approval; tool omitted`, and an approval for a valid empty component (no
imports, no `outline` export) exposed the same 5 tools with `siralos:
rust_outline artifact incompatible; tool omitted`, proving the typed-export
check rejects independently of import linkage. Adapter tests now cover approval
absence, id/ABI/digest mismatches, pre-compilation ordering, absent declaration,
the export-missing and unresolved-import artifacts, the 128-declaration limit,
the real 64 KiB result byte bound (pinned to the Module Host default), and the
activation contract; configuration tests cover the accepted tuple, normalization, and
malformed shapes; a scoped-session test composes with a trusted config and
asserts that a matching tuple reaches typed-export validation while a missing
tuple reports the approval notice. The developer proof still returns
`Denied`/guest calls 0, `Failed("invalid Rust source")`, the truncated-read
`OutputLimit`, and `OutputLimit("rust_outline resource limit")` at 1 fuel.

Closed the reserved-ABI and scoped-record gaps and gathered portability
evidence. The outline ABI is now one constant in
`siralos-adapters::module`, shared by the scoped loader and the generic
declarative path; `apply_declared_modules` resolves the manifest and then
rejects that ABI before any generic activation, so ordinary startup and
`/rebuild` both report `module rust-outline is reserved for the approved scoped
loader and was not applied` (regression test
`declarative_apply_rejects_the_reserved_outline_abi_before_activation` asserts
zero applied modules, no hosts/manifests, and no lock record). A successful
`activate_prebuilt_outline` now returns the resolved `ModuleRecord` (id,
workspace-relative path, verified digest) with the tool. The scoped session
retains that record and its startup `verify_session_lock` decision; `/modules`
renders from that session state (the TUI through a worker report, stdio through
explicit session arguments), so an edited declaration cannot change the active
display. The lock remains advisory and Host approval stays in the trusted user
configuration.

Portability evidence on Windows used two fresh workspaces with byte-identical
portable inputs: the same 889,818-byte component (SHA-256
`6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce`), the same
manifest (SHA-256 `868263c42249ab1a290c81eadf33aac15bccb7f3ffde03839dc294a6fcd2618a`),
the same declaration (SHA-256
`e32b178b5c03d9abe5ff4a875230209d0ca1cbc1eb547415eacd8c09cb2a20fc`), and the
same existing-format `siralos.lock` (file SHA-256
`3dbad601b244e9e12a6c4882cb4836e0fa9810640c818bdb6ef90b4b6f2416a9`; lock
digest `421afc9332912d398d7d0a63d8853666514939456630d0ba28f9d0c323a13814`,
profile digest `4b5bdef96976b4a5a361e2db2aed3b9004451fbd8603cbf6c44e0df92b9bc023`).
A matching local `moduleApproval` exposed the same 6-tool schema including
`rust_outline` and the same `src/session.rs` outline result in both locations;
`/modules` reported `Modules active (session): rust-outline (digest 6b8953f6,
path plugins/rust-outline)` with `lock: current (advisory)`. Removing only
`moduleApproval` from one run left every portable file and the lock
byte-identical, omitted `rust_outline` from the 5-tool schema, and `/modules`
reported `read-scope session: no modules are loaded`. That run issued no
outline call (the scripted provider only issues one for the explicit
`outline allowed` prompt), so the omission is proven by the schema and the
`/tools` projection rather than by an attempted call. The lock was generated
for each workspace by the ignored developer-only
`stage_portable_workspace_lock` helper through the product's own
`current_session_lock` and lock writer, not by a second digest implementation.
Controlled source builds and any lock-format migration remain separate
milestones; Linux verification remains deferred.

**Explicit `siralos profile lock` command (Windows, 2026-11-25).** The explicit
Windows `siralos profile lock` command now writes the advisory `siralos.lock`
from the same scoped composition startup uses: the trusted profile approval
composes the effective policy over the scoped Host rules, and the validated
module record comes from the Host-approved prebuilt outline activation. The
command reuses `current_session_lock` and `write_workspace_lock`; it writes no
file other than `siralos.lock`, and startup and `/rebuild` remain verify-only.
A declared profile that does not apply (for example, one awaiting explicit
approval) is refused instead of writing a module-only lock. An applied replay
profile is refused by the same shared scoped-profile check before any write.
Observed in two fresh workspaces with identical profile, declaration,
manifest, component, and trusted `moduleApproval`: running
`siralos profile lock` from each workspace root exited 0 with
`siralos.lock written (advisory)`.
Both 302-byte lock files were byte-identical at SHA-256
`1b8fe923b041d19d18d9fd9c606e10b4ccbee874c61711c86a92ce78535e41b2`; the
`lockDigest` was
`ed4fd698eee89b18246fd15b293b292e5e64d2dfef36aa87aefaa827d8f22060`, the
`profileDigest` was
`9af6e04a48e31efd4797450ebc1bd7840c5aec07f9d6e5fcbc802da26521e834`, and the
single module entry was `rust-outline` at component digest
`6b8953f666861f55ac1820b5d58b5c49677b27b8f06b4bd59716c27881def9ce`. Scoped
startup (`siralos --permissions`) then reported `Modules active (session):
rust-outline (digest 6b8953f6, path plugins/rust-outline)` with
`lock: current (advisory)` in both workspaces. A `/rebuild` attempt in the
scoped session was refused (`read-scope session: module rebuild is disabled
for this run`) and left the lock hash unchanged. Removing only
`moduleApproval` from one trusted config made the command exit 1 with
`siralos: rust_outline requires Host approval`, and that workspace's lock hash
stayed `1b8fe923b041d19d18d9fd9c606e10b4ccbee874c61711c86a92ce78535e41b2`. A
fresh-workspace before/after file snapshot showed `siralos.lock` as the only
added or changed file. The lock format is the existing advisory format; no
new schema or persistent registry was added. Linux remains deferred.

**Scoped lock reporting without an active module (Windows, 2026-11-25).**
Scoped startup now calls `verify_session_lock` with the actual active module
record set, including the empty set. `/modules` renders the advisory outcome
even when no module loaded; only the no-module/no-lock case keeps the existing
simple message. The ignored `stage_portable_workspace_lock` helper is removed;
the explicit `siralos profile lock` command remains the writer, and the earlier
dated portability evidence above is retained. Observed on Windows with the real
CLI/TUI in one workspace and its trusted config: with `moduleApproval` present,
`siralos profile lock` wrote the lock and `/modules` reported `Modules active
(session): rust-outline (digest 6b8953f6, path plugins/rust-outline)` with
`lock: current (advisory)`; `/tools` listed `rust_outline`. Removing only
`moduleApproval` and restarting left the tool absent and made `/modules` report
`read-scope session: no modules are loaded` plus `lock: stale (advisory)` (the
on-disk lock did not match the recomputed empty-record lock). Restoring the
approval and restarting listed `rust_outline` again and restored `lock: current
(advisory)`. The lock bytes and SHA-256
`1b8fe923b041d19d18d9fd9c606e10b4ccbee874c61711c86a92ce78535e41b2` stayed
unchanged through all three restarts, and `/rebuild` was refused (`read-scope
session: module rebuild is disabled for this run`) without a write. The lock
format and Host approval rules are unchanged; Linux remains deferred.

**Windows manual module recovery proof (2026-11-26).** The independently
reviewed temp-only recovery lane exercised the first Phase 7 manual restore
criterion and passed. The real
Windows `--permissions` TUI projected six tools including `rust_outline`,
called it once, and returned the three expected declarations. The retained copy
held the `6b8953f6...` component, module manifest, Profile/declaration, the
product-written advisory lock, and a small source fixture. A separate local
Host approval stayed outside the copy. Missing or wrong-digest components made
the same Host expose five tools, withhold `rust_outline` with
`COMPONENT_UNUSABLE` or `COMPONENT_DIGEST_MISMATCH`, and report the lock stale.
After the original test root was removed, a fresh root restored only from the
retained files plus the separate approval returned the same tool result
byte-for-byte, with component/manifest/Profile/lock hashes matching and the lock
current. No module source or build directory was needed. The driver's
restored-screen wait timed out while captured output and the provider
transcript showed a complete turn, a test-driver timing note rather than a
restore failure. This proves only the first Phase 7 manual restore criterion.
**Update (2026-11-30).** Staged update builds, the staged preview path, Keep, the
supervised child attempt and the generated report have since shipped and are
recorded in item 5 above. Generation rollback is dropped with the profile
feature (ADR 0045). OS-enforced controlled build verification and the Linux live
proof remain deferred; installation recovery (item 6) closed on 2026-12-18 with
the product-path proof recorded in item 6 above.

**Windows side-by-side staged module preview (2026-11-26).** The known-good
parent process stayed live across two separate preview launches, and its
continuation request retained the earlier user turn, tool call/result, and
current prompt. Parent component, Profile, manifest, and advisory-lock hashes
matched before and after. The old local module approval withheld `rust_outline`
from a five-tool schema with an approval-mismatch notice. A separate test-owned
exact candidate approval exposed and invoked `rust_outline` with the
`bb0e9c62...` candidate active, the advisory lock current, and the same exercised
output as the parent. The candidate is a different-byte existing build from the
same source, not the `de800251...` edited artifact. A footer repaint split the
full rendered final marker, while the raw tail and provider transcript show
completion. This advances the Phase 7 preview criterion only. Production child
build/test orchestration, the generated View, and Keep/rollback remain open.

**Declared-build preflight, lock v2, and verified lock writes (Windows,
2026-11-27).** The reproducible-package work now has a typed contract rather
than a prose recipe. A module declaration may carry `[modules.<id>.build]` —
recipe, toolchain, target, an ordered list of workspace-relative inputs with
SHA-256 digests, and the expected output path and digest — parsed and bounded
in `crates/siralos-adapters/src/module/manifest.rs`, where an unknown field, a
malformed digest, a duplicate input, or an output that is also an input is
refused with `BUILD_DECLARATION_INVALID` (commits `2e9d8ed`, `feb6bbd`). The
lock binds that declaration as `LockBuildIdentity` in
`crates/siralos-core/src/composition/lock.rs` and records `schemaVersion = 2`
in `crates/siralos-adapters/src/lockfile.rs` ([ADR 0042](docs/adr/0042-declared-build-identity-and-lock-v2.md)); a v1 lock keeps loading with its
v1 digest unchanged; the eight pre-existing composition-lock records are
untouched, and the unit-level frozen pins still match (`bb549c6`, `0d15465`). `siralos profile lock` now verifies the
declared build before writing: it re-reads and hashes each input, re-hashes
the output, and refuses the write on any mismatch with
`build drift: BUILD_INPUT_DRIFT <path>` or `BUILD_OUTPUT_DRIFT <path>`
(`crates/siralos-cli/src/interactive/profile.rs`), leaving `siralos.lock`
byte-identical (`679f377`). `/modules` reports the same verdict as an advisory
`build: verified (advisory)` or `build: drift <code> <path> (advisory)` line
beside the existing `lock: ... (advisory)` line
(`crates/siralos-cli/src/interactive/modules.rs`).

Observed on Windows against the 2026-11-26 vendored artifact, whose two
isolated offline roots reproduced 888,410 bytes and SHA-256 `bb0e9c62...`: an
isolated fixture workspace installed that artifact and `siralos profile lock`
wrote `schemaVersion = 2` with
`modules[0].digest == builds[0].output.digest == bb0e9c62...`. The scoped
launch then reported `lock: current (advisory)` and
`build: verified (advisory)` together. Replacing one declared input with
drifted bytes made the same command exit 1 with
`build drift: BUILD_INPUT_DRIFT build/Cargo.lock` while `siralos.lock`
stayed byte-identical, so a drift is refused, never silently written. The
in-tree example artifact is still the 889,818-byte `6b8953f6...` component,
so `crates/siralos-adapters/src/tool/rust_outline_proof.rs` keeps its pinned
constant valid.

B3 landed as `d702b8e`: five `composition-lock-build` scenarios pin a bound
v2 lock, a declaration with no build staying v1, input reordering, a drifted
input digest, and a build naming an undeclared module, with a new harness
subject and matching contract and record validators; the eight frozen
`composition-lock` records are untouched. The version debt this slice created
is closed: `732bf7a` bumps the corpus to 96 and re-stamps the manifest, the
harness constant, both digest-bound post-freeze documents and the fourteen
version-sensitive negative fixtures, leaving the two self-digest fixtures
deliberately wrong so they still refuse for the reason they name. The version
now names one corpus digest again.

The full gate ran on 2026-11-27 with the file sandbox lifted and `TEMP`
redirected (the numbers are in §10): the differential audit holds 309/309
applicable required scenarios with four platform skips and one accepted
informational deviation. What stays unproven is the POSIX half, Linux and macOS
reproducibility, whole-host hermeticity, and an OS-enforced build control — on
Windows the build control stays unavailable, so the preflight is an integrity
check over declared bytes, not an enforced build. Phase 3 and Phase 4 remain
open.

_Verification (before the Phase 8 extraction)._ `npm run check` passes end to
end on this tree (siralos-adapters 539 with 2 ignored, domain-conformance 28,
siralos-cli 524 with 1 ignored, siralos-core 608, siralos-harness 244 with 2
ignored — 1,943 passed, **6 ignored** (adapters 2, the component integration
test 1, the CLI lock-staging helper 1, harness 2), 0 failed), and
`npm run check:differential` holds **351/351 applicable required** v92 parity
with four explicit platform skips and one accepted informational deviation.
The Phase 8 extraction later moved 20 tests from core to the harness; the
current counts are 588/264 with the same 1,943 total.

Still unverified for the listing slice: the redirected-leaf row (Windows cannot
create the file symlink on this host, `os error 1314`), no Unix run (the route
is Windows-only and refuses by construction elsewhere), and the live Explorer
interaction. The handle-bound listing is now the Windows production route for
the one-run `siralos --permissions` session; ordinary launches keep the
name-based route.

Unverified platform behavior: the Windows case-variant denial is exercised by a
Windows-only adapter test; Unix and macOS case folding is covered only by the
core decision test, and no Unix/macOS run was made here. Policy interaction with
symlinked or junctioned directories is not exercised for the policy; the
containment resolver's own escape tests remain the coverage for that surface.
