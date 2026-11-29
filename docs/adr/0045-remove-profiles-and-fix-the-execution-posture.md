---
id: ADR-0045
status: accepted
domains: [security, architecture, configuration]
paths:
  - SECURITY.md
  - AGENTS.md
  - docs/architecture/README.md
  - crates/siralos-core/src/security.rs
  - crates/siralos-core/src/research.rs
  - crates/siralos-core/src/doctor.rs
  - crates/siralos-adapters/src/config.rs
  - crates/siralos-adapters/src/workspace_config.rs
  - crates/siralos-core/src/composition.rs
  - crates/siralos-cli/src/interactive/config.rs
  - crates/siralos-cli/src/interactive/session.rs
  - schemas/user-config.schema.json
  - harness/src/harness/subjects/r13_authority.rs
  - harness/src/harness/subjects/r13_reference.rs
  - harness/src/harness/subjects/provider_config.rs
  - tests/differential/corpus
  - tests/differential/evidence/post-freeze
supersedes: []
---

# ADR 0045 - Remove Profiles and Fix the Execution Posture

- Status: accepted (owner directive 2026-11-28)
- Date: 2026-11-28
- Related: ADR 0043 (permission-only command execution), ADR 0038 (default
  mutable and execution tools), ADR 0036 (lean product, composition, and
  extension model), SECURITY.md (the security contract)
- Supersedes, in part: ADR 0036 sections 6, 8, 9 and 14 where they name a
  Profile as the composition unit; ADR 0038 section 5 (the `bash` profile
  mapping); ADR 0044 section 1 where the lock's `profileDigest` is read as a
  posture selection. Each of those ADRs keeps its historical text and gains a
  status note pointing here.

## Context

The owner directive is that Profiles are **not a feature** and must be
removed. Slice S1 is the zero-behaviour-delta slice: delete the sandbox profile
selection and its built-in presets, which production never read.

The premise was verified before anything was deleted, and it held:

- `UserSandboxProfileId` and `UserSandboxConfig` lived only in
  `crates/siralos-adapters/src/config.rs`; no permission decision read either.
- `siralos_core::security::create_default_policy` and `get_built_in_profile`
  had no production call site. The only consumers were the differential
  harness and the deleted module's own tests.
- The live authority was, and is, the three-rule Host table in
  `crates/siralos-cli/src/interactive/config.rs` (`session_host_rules`):
  `workspace.read` Allow, `workspace.write` Ask, `process.execute` Ask.

`SECURITY.md` described "Built-in profiles" as if a user could select one of
them. That claim was false: the trusted configuration parsed a `sandbox.profile`
value, echoed it in diagnostics, and then no gate ever consulted it. The
document is corrected here rather than translated, because a security contract
that describes a selector that does not select anything is worse than one that
describes the posture that is actually compiled.

## Decision

### 1. One fixed, compiled-in execution posture

The execution posture is a compile-time property of the Host. It is one table:

| Capability          | Rule                |
| ------------------- | ------------------- |
| `workspace.read`    | Allow               |
| `workspace.write`   | Ask                 |
| `process.execute`   | Ask                 |
| `outside.request`   | Allow (scoped only) |
| `outside.read`      | Ask (scoped only)   |
| `network.outbound`  | Deny                |
| `research.fetch`    | Deny                |
| `git.inspect`       | Deny                |
| `godot.*`           | Deny                |
| `reference.inspect` | Deny                |
| `self.inspect`      | Deny                |

Three properties are part of the decision, not decoration:

- **Allow is not unconditional execution.** Every Allow row still passes the
  Host's own gates — workspace containment, protected behavioral configuration,
  stale-state checks, and the approval gate that is independent of the rule.
  The table states who the Host is willing to authorize, never what one gate
  implies about another.
- **Ask is never inferred.** An Ask row is satisfied only by a one-time,
  digest-bound approval for the exact action. Nothing in this table becomes
  allowed-with-approval that was not already Ask before this ADR; the deletion
  cannot widen anything.
- **Deny is the default, including by absence.** A capability with no row in
  the table fails closed with no permission rule. The absence rule is what keeps
  the table total without listing every optional-domain capability.

As compiled today the Host composes three base rows — `workspace.read` Allow,
`workspace.write` Ask, `process.execute` Ask — and adds the `outside.*` pair
only for the scoped session (`siralos --permissions` on Windows):
`outside.request` Allow, which asks the user for one exact absolute path and
reads no bytes while preparing it, and `outside.read` Ask, the separate
one-time-approval-gated read of exactly that path. Every other row is Deny by
absence, which is the same decision as an explicit Deny. Both scoped rows are
scoped-only in the strict sense — they cover the one path the user selected and
nothing else outside the workspace — and the scoped pair is the only place they
are composed.

### 2. No user-selectable presets and no workspace-expressible authority

- The trusted user configuration has no `sandbox` section. A configuration
  that names it — with a profile, with the retired backend key, or with
  anything else — is refused as an unknown section, exactly like any other
  section the schema does not define.
- The seven built-in ids (`inspect`, `develop-offline`,
  `validation-offline`, `godot-probe-offline`,
  `godot-recovery-probe-offline`, `godot-diagnostics-offline`,
  `godot-lsp-local`), their preset policy tables, the minimal profile facts,
  `create_default_policy`, `get_built_in_profile`, and the
  profile-constrained three-argument evaluator with its constraint rules are
  deleted from `siralos-core`. The two-argument evaluator over the Host's own
  rule table is the only capability decision left.
- A workspace cannot grant or broaden authority. There is no project-level knob
  that selects a posture; a workspace profile that declares capability rules may
  only narrow these Host rules toward deny, and a widening request refuses the
  whole profile rather than being clamped (the Stage 5.2 narrowing-only rule,
  unchanged here). Behavioral configuration stays protected from ordinary
  mutation, and no approval can widen it.
- The doctor no longer advertises a sandbox section in its published
  configuration surface, so `configSchemaRevision` moves with the surface it
  claims to describe. The doctor's `sandbox` **area** survives: it reports
  posture facts, which is observation, not selection.
- The published JSON schema (`schemas/user-config.schema.json`) loses the
  section in the same change, so the machine-readable contract and the parser
  cannot disagree.

### 3. What is deliberately not in this slice

Two decisions belong to later slices and are named **open** here rather than
smuggled in:

1. **Provider-route relocation (executed, section 5).** The route now lives in
   the trusted user configuration; a workspace cannot express a provider, model,
   credential, endpoint, protocol, display name, replay flag or approval. The
   corpus moved to v99 with the route projection and the retired approval key.
2. **Context and skills re-homing (executed, section 6).** The context control
   and the skill selection now live at the top level of the workspace document,
   apply whenever the document validates, and are no longer profile fields. The
   remaining profile vocabulary (name, permissions, modules) is retired in S3.3.

The workspace profile document now survives as a **composition input** for the
permission overlay and the accepted-but-ignored module filter, and not as an
execution-posture selector, a provider route, a context control, or a skill
selection. ADR 0036's Profile-as-composition-unit language is superseded only in
these respects: nothing in S1 changes how a workspace profile is declared,
approved, locked or reloaded, S3.1 changes only where the route lives, and S3.2
changes only where the context control and skill selection are declared and when
they apply.

### 4. Differential evidence

No frozen record is edited. The corpus moves to v98 with a printed audit:

- `security-permissions-matrix` is **retired** with both digests; eight of its
  ten cases measured the deleted preset table and the profile-constrained
  evaluator. `security-permissions-matrix.fixed-posture` carries the surviving
  cases (one-time approval digest binding, protected behavioral-configuration
  classification).
- `capability-doctor-injected` and `research-policy-set` are **superseded**
  in place: the doctor's section list changes with the schema, and the research
  gate records the one posture instead of a seven-profile sweep.
- `user-config-matrix.permission-only` is replaced by
  `user-config-matrix.fixed-posture`: the sandbox echo dies with the echo,
  the invalid-profile case dies with the profile vocabulary, and the deleted
  section is refused as an unknown section by its own case.

### 5. S3.1 — the provider route moves into the trusted user configuration

The route was the last authority-bearing part of the workspace profile, and it
was the wrong shape for the job: a repository could name the provider, model,
credential, endpoint, protocol, display name, and replay flags that the session
then used. Those are machine-local trusted settings, so S3.1 moves them into
`~/.siralos/config.json` and removes them from `[profile]` entirely.

**The exact configuration shape.** One new top-level section, camelCase keys,
every value validated at the boundary by the same core validators, bounds, and
mutual exclusion the retired profile fields used:

```json
{
  "provider": {
    "provider": "openai",
    "model": "gpt-4o",
    "credential": "env:OPENAI_API_KEY",
    "endpoint": "https://api.example.com/v1",
    "protocol": "openai-responses",
    "modelDisplayName": "Example Model",
    "recordReplay": false,
    "replay": false
  }
}
```

Every key is optional; an absent section declares no route. The credential may
be `env:NAME`, `key:VALUE`, or a bare legacy env name. `recordReplay` and
`replay` are mutually exclusive, and `protocol` is the closed set
`openai-completions` (default), `openai-responses`, `anthropic-messages`.
The credential is never rendered: every Debug projection prints `[REDACTED]`,
and no diagnostic derived from the route echoes a value.

**A workspace that used to declare a route is refused, not ignored.** Parsing
`[profile]` now rejects `provider`, `model`, `credential`, `endpoint`,
`protocol`, `model_display_name`, `record-replay`, and `replay` with one
hard refusal that names the keys and the file the route belongs in. Silently
ignoring them would leave a repository that believes it configures a model
while the session reads a different one — the exact mismatch the split is
for. The refusal is whole-profile, so an old document cannot half-apply, and
it never echoes a value (that `credential` key used to hold a literal secret).
The same rule covers `[profile.context_system]`, whose opt-in retired in this
slice.

**Approval and relocation consequences.**

- `profileApproval` is removed from the trusted configuration and is refused
  as an unknown section, exactly like `sandbox` after S1. There is no
  approval digest to print: `--profile-digest` is gone, and the trusted
  configuration projects no profile digest at all (always null, because no
  such field exists).
- The advisory lock's `profileDigest` key is unchanged in this slice (the
  lock schema does not move here) and is removed in S4, when the lock itself
  stops describing a workspace profile.
- The three route writers (add/edit, model switch, removal) write the trusted
  configuration through the shared observed-write token and `stage_atomic`
  with mode `0600`, re-parsing the staged bytes before the swap. They create
  no workspace file, so a route write cannot widen what a repository can say.
- `/reload` recomposes the route from the trusted configuration and keeps
  only its user-configuration revalidation half. The workspace profile is
  still read for policy, context, and skills — and still cannot express a
  route.

**Differential evidence (v99).** No frozen record is edited:

- `capability-doctor-injected` is **superseded** in place: the published
  configuration surface gains the `provider` section, so the section list —
  and the `configSchemaRevision` it derives — moves with the surface the
  product actually parses.
- `user-config-matrix.fixed-posture` gains the provider projection in its
  full case and a `retired-profile-approval` case that is refused as an
  unknown section, replacing its post-freeze expectation record.
- `security-permissions-matrix.fixed-posture` stays byte-identical: the
  compiled posture table is untouched, which is the no-widening proof.

### 6. S3.2 — context policy and skill selection move to the document level

The context control and the skill selection were the last two composition
values living inside `[profile]`. Neither has a granting direction: a context
control can only narrow what the session claims about content (Live/Pinned/
Frozen visibility), and a skill selection can only bind declarative guidance
whose resolution digest literally carries `authority = none`. They are
therefore not posture, and S3.2 moves them to top-level keys of the workspace
document.

**The exact shape.** Two top-level keys beside the still-existing `[profile]`
table:

```toml
context = "live"                 # or: [context] kind = "pinned", digest = "<64 hex>"
skills = ["my-skill", "guest"]   # unique printable names, at most 128

[profile]
name = "offline-dev"

[profile.permissions]
"workspace.read" = "allow"
```

`context` accepts the same two forms, the same frozen 5.3 constructor, and the
same bounds the nested key did (`live` must not carry a digest;
`pinned`/`frozen` require one; an unknown field refuses the document).
`skills` accepts the same bounded array (128 entries, 128 bytes per name,
unique, printable). Both are parsed by the same parser bodies, bounds, and
diagnostics that read the nested keys, retargeted from the
`[profile.context]`/`[profile.skills]` key path to `[context]`/`[skills]`.
A malformed value still leaves the whole document unapplied with a truthful
diagnostic (5.2 semantics). An unknown top-level key is still ignored by the
workspace loader; S3.3 closes the top-level set. The harness's profile-document
projection keeps its pre-existing closed root key set, so a differential
`composition-profile` document still refuses any root key but `profile`.

**Why no digest is needed.** A digest exists to bind something that can grant
or widen authority. The composition digests bind the permission overlay (the
effective-policy identity) and the module/build identities; context and skills
cannot widen anything, so hashing them into the advisory lock would claim an
authority identity they do not have. `siralos.lock` therefore keeps its
current `profileDigest` payload in this slice (the lock itself moves in S4),
and the corpus needs no new record. The session's non-live-state digest still
covers both values: a live reload that changes them must revoke live authority,
which is change detection, not an authority identity.

**The behavioural consequence: a control now applies whenever the document
validates.** Both consumers used to gate on
`effective.applied_profile.is_some()`: with no profile, or with a profile
refused for widening, a declared context control and a declared skill selection
were silently dead. S3.2 removes that gate. The document is the unit that
validates, so a top-level control applies whether or not a profile applied, and
a selection advertises whether or not a profile applied. An invalid document
still applies neither. The retired nested spellings are refused by name —
`[profile.context]` and `[profile.skills]` each get a message naming the
top-level replacement — because silently ignoring them would leave a repository
believing it configured a control the session never composes.
`[profile.context_system]` keeps its own S3.1 refusal.

**Renames.** `siralos-adapters::profile_config` is
`siralos-adapters::workspace_config`; `WorkspaceProfileLoad`,
`WorkspaceProfileSnapshot`, and `WorkspaceProfileWriteToken` are
`WorkspaceDocumentLoad`, `WorkspaceDocumentSnapshot`, and
`WorkspaceDocumentWriteToken`; the loaders are `load_workspace_document*`,
and the observed-write extraction in `crate::atomic` is untouched. The shared
skill resolver `resolve_profile_skills` is `resolve_skill_selection`, whose
name-level half `resolve_skill_names` is what the names-only session
advertisement calls, so the shipped path and the pinned scenarios share one
selection rule.

**Differential evidence (v99, unchanged).** No corpus record moves and no
frozen record is edited: the eight `composition-skills` scenarios
(four `composition-skills`, four `composition-skill-consumption`) and the
four `composition-context-control` scenarios stay byte-identical, the corpus
version stays 99, and the manifest digest does not move.

### 7. S3.3 — the profile table is retired and the key set is closed

S3.3 deletes the last of the profile vocabulary and closes the workspace
document. No workspace can name a profile, a capability rule, or a composition
object any more.

**What is deleted.** The profile record and its whole resolution/evidence family
— `ProfileRecord`, `ProfileOverlayEntry`, `NarrowedProfileOverlay`,
`resolve_profile_overlay`, `default_profile_resolution`,
`ProfileResolution`, `ProfileRefusal`, `DeclaredProfile`,
`declare_profile`, `compose_effective_policy`, `EffectiveRunPolicy`,
`ProfileEvidence` and `EffectivePolicyEvidence` with their constructors and
renderers — plus the profile-scoped module-selection and activation-filter
machinery, the `[profile]` parser arms and the four key refusals that replaced
them, and the workspace-document snapshot/write-token aliases (the snapshot
loader now names `ObservedFile<WorkspaceDocumentLoad>` directly, and the
write-token loader had no caller).

`ProfileValidationError` becomes `CompositionValidationError` because the
provider route and the lock still validate their own values. The widening
refusal dies with the overlay it refused.

**The closed key set.** `siralos.toml` accepts exactly three top-level keys:
`[modules]` (each module still under `[modules.<id>]`), `[context]`, and
`[skills]`. Every other top-level key is refused as unknown, and neither the
key nor a value is echoed. A `[profile]` table is refused with one typed
message that names the retired table and the migration:

> The [profile] table is retired: a workspace cannot declare a profile, and
> Host workspace authority is fixed. Modules stay under [modules.<id>], the
> context control under [context], and the skill selection under [skills].
> Remove the [profile] table from siralos.toml.

**Why the refusal is hard, not silent.** A profile could once _narrow_ the
Host's rules. If a stale document that set `workspace.write = "deny"` were
merely ignored, the session would run under the Host's Ask rule while the
repository's own file claimed mutation was denied — a document that lies about
the posture in the safe-sounding direction, which is the direction nobody
re-checks. Refusing the whole document makes the mismatch loud. Fail-closed
means the document composes nothing: no context control and no skill selection,
because it is the unit that validates, and it does not validate. The refusal is
whole-document, so a stale table can never half-apply.

The refusal is scoped to what this reader owns. `[modules.<id>]` is a
separate namespace read by the module loader, so a refused document's declared
modules still apply — that is not a hole, because a declaration grants no
authority and Host authority gates every activation (ADR 0040), but it is said
plainly here so "the document composes nothing" is never read as "the file is
inert".

**The historical record keeps its vocabulary.** ADRs, the wayfinder decision
log, dated research notes, and ROADMAP/CHANGELOG are records of what was
decided when, so they are not rewritten; product code, live root documents,
and the checked-in evidence carry none of the deleted names. The one exception
in the code is negative evidence: three test fixtures spell the retired
approval key literally to prove it is refused as an unknown section.

**What the session composes.** The session composes `session_host_rules()`
directly. `effective_profile_identity()` collapses to the stable Host-default
constant for now: the lock's `profileDigest` derives to null, the lock schema is
untouched, and S4 removes the field with its layout consumer. Until then the
desktop layout store keys every workspace with that one constant.

**Differential evidence (v100).** No frozen record is edited, and the printed
audit names every move:

- **Retired with digest-bound entries (16):** `composition-profile.*`,
  `composition-effective.*`, `composition-plugin-selection.*`, and
  `composition-plugin-activation.*`. These subjects were authored after the
  freeze, so each one's reference record is a post-freeze _expectation_ record.
  A retirement now binds whichever record authorised the scenario: a frozen
  oracle record or a post-freeze expectation record. The expectation record
  stays byte-identical in `expectations.json`, exactly as a frozen oracle record
  stays byte-identical in `oracle.json`, so both digest claims remain
  re-derivable; the membership rule is unchanged (present in the reference set,
  absent from the corpus). A retired-subject binding that names an
  expectation-backed subject feeds the same hardcoded acceptance-by-name set the
  frozen bundle uses.
- **New subject `workspace-document`, four candidate-authored expectation
  records, authored from real harness runs:** the `[profile]` refusal with its
  migration message, a top-level `provider`/`model` key refused as unknown,
  the surviving `context`/`skills` keys parsing and surfacing, and an unknown
  top-level table refused.
- **Byte-identical:** the 13 `composition-lock*` scenarios and
  `security-permissions-matrix.fixed-posture`. The lock schema does not move and
  the compiled posture table is untouched — that is the no-widening proof.
  `composition-skills.*`, `composition-skill-consumption.*`,
  `composition-context-control.*`, `composition-lock-verify.*`, and
  `composition-lock-build.*` are unchanged.
- **Re-stamped together:** the corpus manifest, `corpusSha256`/`entriesSha256`,
  the contract and harness corpus constants, both evidence lists, every negative
  fixture, and the reachability ratchet.

## Consequences

- One fewer authority vocabulary. The capability decision is the Host table;
  there is no second object graph that can disagree with it.
- A security document that describes what the binary does. `network.outbound`
  and `research.fetch` are denied because **no approval protocol exists** for
  them, not because a preset said so; a future protocol is its own decision.
- The retained evidence is honest about the deletion: the frozen matrix stays
  byte-identical in the pinned oracle, its absence from execution is bound by
  digest, and the replacement records were authored from real candidate runs.
- Negative capability: a configuration that still names `sandbox` now fails
  loudly instead of being silently ignored. That is a deliberate, visible
  break for anyone who set the key; it was already inert.
- A workspace cannot lie about its posture. The remaining document keys
  (context, skills, modules) grant nothing, and the one key that used to _look_
  like a posture statement is refused instead of honoured, so "my repository
  denies writes" is either true or a startup error — never a silent assumption.
- The lock keeps its schema and loses its meaning in one deliberate step: S3.3
  makes `profileDigest` derive to null while the field and its layout consumer
  live to S4, so no lock file changes shape in this slice and no pinned lock
  record moves.
- S4 has since executed that move: [ADR 0044](0044-lock-schema-v3-host-composition.md)
  §6-8 record lock schema version 4 (the v3 payload without `profileDigest`,
  with v1-v3 still readable and migrating on an explicit rewrite), the desktop
  layout re-keyed to one host token with its orphan-file policy, and the
  composition-lock scenarios' successor expectation records at corpus v101.

## Alternatives rejected

- **Translate the profiles into presets elsewhere.** Deletes nothing and keeps
  two authorities that can drift.
- **Keep the parser and stop advertising the key.** Leaves a configuration
  surface that parses a selection nothing reads — the exact defect this ADR
  removes.
- **Make the posture configurable "safely".** The owner's position is that
  Profiles are not a feature; a compiled-in posture with a fail-closed default
  is the smallest thing that can be true.
