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

1. **Provider-route relocation (open).** The provider route is still resolved
   from the workspace profile document. Moving it out of the profile — and
   deciding what, if anything, replaces the profile's authority-bearing fields
   — is a separate decision with its own corpus impact.
2. **Context and skills re-homing (open).** Context policy and skill selection
   are still carried by the workspace profile. Re-homing them, and retiring the
   remaining profile-composition vocabulary, is a separate decision.

Until those land, the workspace profile document survives as a **composition
input** (provider route, context policy, skills, modules) and not as an
execution-posture selector. ADR 0036's Profile-as-composition-unit language is
superseded only in that respect: nothing in this slice changes how a workspace
profile is declared, approved, locked, or reloaded.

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

## Alternatives rejected

- **Translate the profiles into presets elsewhere.** Deletes nothing and keeps
  two authorities that can drift.
- **Keep the parser and stop advertising the key.** Leaves a configuration
  surface that parses a selection nothing reads — the exact defect this ADR
  removes.
- **Make the posture configurable "safely".** The owner's position is that
  Profiles are not a feature; a compiled-in posture with a fail-closed default
  is the smallest thing that can be true.
