---
id: ADR-0044
status: accepted
domains: [architecture, product, configuration, reproducibility]
paths:
  - docs/development/PROJECT_CONTEXT.md
  - crates/siralos-core/src/composition/lock.rs
  - crates/siralos-adapters/src/lockfile.rs
  - crates/siralos-cli/src/interactive/model.rs
  - crates/siralos-cli/src/interactive/profile.rs
  - crates/siralos-cli/src/desktop/layout.rs
  - crates/siralos-cli/src/desktop/mod.rs
  - crates/siralos-cli/src/session_worker.rs
  - harness/src/harness/subjects/composition.rs
  - tests/differential/corpus
  - tests/differential/evidence/post-freeze
supersedes: []
---

# ADR 0044 - Lock Schema Version 3: the Declared Host Composition

- Status: accepted (implementation record, 2026-11-28)
- Date: 2026-11-28
- Related: ADR 0036 section 11 (lockfile semantics) and section 12 (explicit
  lock mutation), ADR 0042 (declared build identity and lock v2), ROADMAP
  section 11 item 4

## Context

Item 4 of the delivery order asks the lock to bind "the selected Host and
Profile, stable shared guidance, and the declared desktop layout, renderer,
and modules". ADR 0042 delivered the Profile, module and declared-build
bindings and stated the gap rather than implying it: the lock bound "modules,
the effective-policy digest, and declared builds. It does not bind the selected
Host, stable shared guidance, the desktop layout or the renderer."

Four facts constrain the remaining binding:

1. The lock has exactly one writer, the explicit `siralos lock`
   command, and it composes no session and opens no window. ADR 0036 section 12
   forbids the composition path from writing the lock, so a value the writer
   cannot establish is a value it cannot record. The writer is the terminal
   composition, which is why it records the terminal renderer (section 3).
2. The declared desktop layout is real state: one bounded width token per
   effective Profile under `~/.siralos/desktop-layout/`, written by the
   desktop window and, since this change, read only by the lock derivation.
3. The Host ships more than one built-in guidance text, and the lock is shared
   across the compositions that use them.
4. The renderer is the one field that varies with the frontend rather than
   with the workspace. That variation is the point of binding it: a lock names
   the composition that produced it.

## Decision

### 1. Schema version 3 is additive to version 2

> **Status note (ADR 0045, 2026-11-28; profile retired in S3.3).** `profileDigest`
> used to bind the approved workspace profile document as a composition input.
> It was never a posture selector — no lock field, and no lock writer, can
> express or select an execution rule, and the execution posture is compiled
> in. With the profile table retired there is no such document any more, so
> `profileDigest` now derives to `null` while the schema stays exactly as
> described here; S4 removes the field and the desktop-layout consumer that
> keys off the effective-profile identity. Read this section with that
> correction; the schema itself is unchanged in this slice.
>
> **Status note (S4, 2026-11-28).** S4 executed: schema version 4 drops
> `profileDigest` and re-keys the desktop layout to one host token. Section 6
> records the payload, the read/migration rules for v1-v4, and the layout
> re-key with its orphan-file policy. Everything in sections 1-5 below stays
> accurate for a v3 file, which remains readable.

The v3 payload is the v2 payload (profileDigest, modules, declared builds)
plus four Host fields, bound **inside** the one lock digest:

| Field            | Type                                       | Meaning                                                                   |
| ---------------- | ------------------------------------------ | ------------------------------------------------------------------------- |
| `hostVersion`    | required string, 1..=64 bytes, no controls | the `siralos` binary's own version (`CARGO_PKG_VERSION`)                  |
| `renderer`       | optional `"tui"` or `"desktop"`            | the frontend the composing process presents through                       |
| `layoutDigest`   | optional 64-hex                            | SHA-256 of the Profile's declared desktop layout bytes, exactly as stored |
| `guidanceDigest` | optional 64-hex                            | SHA-256 of the Host's built-in system guidance bytes, exactly as compiled |

The digest frame is `siralos:WorkspaceLock:v3\0` plus the canonical payload,
so the version itself is bound. Absent options are written as explicit nulls
in the payload: adding a key by hand therefore changes the digest and is
refused as corruption rather than being read as "absent". The v1 and v2
payloads are byte-identical to what they were, so every previously recorded v1
or v2 digest still reproduces.

### 2. Guidance: the Host's built-in system guidance is bound; the scoped text and the personal prompt are not

The code was read before the field was added, and it ships two built-in
compositions of guidance:

- `SIRALOS_SYSTEM_INSTRUCTIONS` (`crates/siralos-cli/src/interactive/model.rs`,
  1,576 bytes at this change) is the stable, machine-independent text the
  ordinary Host composition supplies as its own instructions. It is a
  compile-time `&'static str` in the binary.
- `SCOPED_SYSTEM_INSTRUCTIONS` (same file, 973 bytes) is a second, narrower
  text for the one-run scoped read-only composition, selected in
  `crates/siralos-cli/src/interactive/session.rs` by `scoped`.

`guidanceDigest` is the SHA-256 of exactly the `SIRALOS_SYSTEM_INSTRUCTIONS`
bytes, and production always sets it. The scoped text is deliberately not
bound, for a different reason than the renderer: the writer composes no
session, so it could only record a text it picks by convention rather than the
text a run receives, and both compositions derive the same advisory lock
(the scoped startup verifies it through `scoped_lock_and_build`, and the
recorded B2 acceptance requires a lock written by `siralos lock` to
verify current inside a scoped composition). A session-shaped guidance digest
would therefore be a value the writer cannot establish and would make the same
workspace produce two locks with no field able to say which one was meant.
Binding one stable text is honest for both compositions; binding "whichever
text this session received" is not. The renderer differs from guidance in
exactly this respect: the writer _is_ a composition and can declare which one,
and a frontend that presents through the other one is meant to notice.

The user's personal `prompt.md` is never bound. It is machine-local user text,
not Host identity, and a lock two machines compare must not depend on one
machine's personal file. This is the current rule, not a placeholder: the field
that would bind it is not in the schema.

### 3. Renderer and layout

The renderer is declared once per process by the CLI composition root
(`crates/siralos-cli/src/interactive/model.rs`): the terminal frontend is the
default, and `crates/siralos-cli/src/desktop/mod.rs` declares the desktop
before it spawns its worker. `siralos lock` is the terminal
composition's explicit lock operation, so it records `"tui"`; the writer never
guesses a window that is not running.

Stated plainly, because it is a real limitation: **no command writes a
`renderer = "desktop"` lock.** The desktop is presentation-only and section 12
forbids it writing the lock from the composition path, so a desktop
composition over a terminal-written lock reports the advisory stale condition
and there is no in-product repair yet. That report is truthful — the lock
names a composition the desktop did not use — and the alternative (letting the
desktop claim the terminal renderer) would make the field a constant that
describes nothing. A desktop lock writer is future work, not a hidden gap.

The layout digest is read from the same per-Profile declaration the desktop
writes, keyed by the effective-Profile identity the layout store already uses.
Three rules make it truthful rather than convenient:

- an absent file is `null` — no declaration, no digest;
- an unreadable, oversize, non-regular, or unsupported token is an error, not
  a null, so the lock never claims "no layout" while one exists. This is
  stricter than the desktop window, which falls back to the default width with
  a display notice: applying a width is cosmetic, while recording an identity
  is a claim, and a claim the Host cannot establish must not be made;
- the writer re-reads the exact bytes through the bounded complete-read
  primitive immediately before staging and hashes them, exactly like a declared
  build input. A layout that changed after composition refuses the write with
  `LAYOUT_DRIFT`; a read failure refuses with `LAYOUT_UNREADABLE` or
  `LAYOUT_TOO_LARGE`. The declaration and the lock must agree in both
  directions: a lock that binds a digest must be handed the file it describes,
  and a lock that binds none may not silently drop a declared layout. The host
  path is never serialized and never appears in a diagnostic.

### 4. Read and migration rules

- An absent `schemaVersion` still means version 1; `1`, `2` and `3` are
  accepted and any other value is refused. (Section 6 widens the accepted set
  to `1`-`4`; the rest of this section describes the v1-v3 rules as they were
  written, and section 6 states which of them v4 changes.)
- A version-3 file must carry `hostVersion`; a file that declares version 3
  without it is refused with `A schema version 3 siralos.lock requires
hostVersion.`
- A version 1 or 2 file must not carry any v3 field: it is refused with
  "declares <field> but is not schema version 3 or 4; regenerate it" (the
  message names both versions that bind the field), the same treatment
  `builds` already receives below version 2.
- Every accepted file is re-derived from its parsed identities and compared
  with the stored `lockDigest`, so a hand-edited field of any version is
  typed invalid. Unknown root fields, unknown module/build entry fields, and
  an unknown renderer token are refused.
- A v1 or v2 file still loads and verifies against its own payload. A
  composition that now binds more than the file records reports the advisory
  stale condition — that is the migration signal ADR 0036 section 12 asks for,
  not a hard failure. Re-running `siralos lock` rewrites the file at the
  version this build writes (version 4 since §6).
- The v1, v2 and v3 constructors stay because frozen digests, the differential
  harness's composition subjects, and several adapter tests pin them. No
  production path writes anything but the version §6 defines.

### 5. What version 3 deliberately does not bind

- the personal `prompt.md` (machine-local user text);
- approvals and module approvals (machine-local authority; binding them would
  make the lock a permission artifact);
- the one-run scoped composition's narrower guidance text (composition
  variant; see 2);
- provider, model, endpoint, and routing, which remain routing configuration
  as recorded in decision 114 Q5.

### 6. Schema version 4: the profile dimension is removed (S4)

ADR 0045 retired the profile table. Version 4 is the schema that stops
pretending the lock still describes one: it is the version-3 payload **without**
`profileDigest`, and it is the only format this build writes.

| Field            | v4                                                |
| ---------------- | ------------------------------------------------- |
| `hostVersion`    | required string, 1..=64 bytes, no controls        |
| `renderer`       | optional `"tui"` or `"desktop"`                   |
| `layoutDigest`   | optional 64-hex, the host's declared layout bytes |
| `guidanceDigest` | optional 64-hex, the built-in guidance bytes      |
| `modules`        | the same sorted module identities                 |
| `builds`         | the same sorted declared build identities         |
| `profileDigest`  | **not part of the v4 payload; refused by name**   |

The reader keeps `profileDigest` in its known-key set because v1-v3 files
still bind it; what version 4 removes is the key from its own allowlist, which
is why a v4 file that carries it is refused by name instead of being read as a
null. That is the one behavioural difference between "known" and "allowed" here,
and it is deliberate: refusing loudly is the migration signal.

The digest frame is `siralos:WorkspaceLock:v4\0` plus the canonical payload, so
the version is bound and a v4 digest can never collide with a v3 digest of the
same declarations. Absent options are still written as explicit nulls, exactly
as in version 3. The key is not "present and null": it is gone, and a v4 file
that carries it is refused by name (`schema version 4 does not bind
profileDigest; regenerate it`) rather than silently read as absent — a stale v3
file relabelled `schemaVersion = 4` is a migration mistake, not a declaration.

**Read and migration rules.** They extend section 4 rather than replacing it:

- `schemaVersion` accepts `1`, `2`, `3`, `4`; an absent marker is still
  version 1, and anything else is refused.
- A version-3 or version-4 file must carry `hostVersion`; the refusal names the
  version it read. A version 1 or 2 file must carry no host field.
- `profileDigest` is bound by v1-v3 only. A v4 file that carries it is refused;
  a v1-v3 file that omits it still reads (the field was always optional).
- Every accepted file is re-derived from its parsed identities **against its own
  payload** and compared with the stored `lockDigest`, so a v3 file verifies as
  `current` against itself.
- A composition that now writes v4 compares that v4 digest with the stored one
  and reports the advisory `stale` condition instead of failing. Re-running
  `siralos lock` rewrites the file at version 4, which is the migration: it is
  explicit, never automatic on read (section 12 of ADR 0036).
- The v1, v2 and v3 constructors stay: frozen digests, the differential
  harness's composition subjects, and adapter tests pin them. No production path
  writes anything but version 4.

### 7. The desktop layout is re-keyed to one host token

The layout digest used to be keyed by the effective-profile identity. With the
profile retired that identity collapsed to a host-default constant, which is
the shape of a layout dimension that no longer means anything. S4 finishes the
move:

- the store has **one** token file, named by a compile-time host layout token
  (`~/.siralos/desktop-layout/host-default.width`); no caller can supply an
  identity, and the token is not derived from any composition;
- `HOST_DEFAULT_PROFILE_IDENTITY` and `SessionStatus.effective_profile_identity`
  are deleted, so no frontend can key presentation state off a profile that does
  not exist;
- the file stem is deliberately unchanged, so a width saved on this machine
  before the re-key still applies. What changed is the meaning of the key, not
  its spelling.
- files left behind by the retired per-profile keying — `<digest>.width` under
  the same directory — are **orphans**. The product never reads, rewrites, or
  deletes what it cannot verify: no enumeration, no cleanup, no migration of
  those bytes, and an orphan never blocks startup (the store simply reads its
  own token). This is the same rule the checkpoint store already follows for
  unexpected content.

The lock's `layoutDigest` keeps binding the exact bytes of the one token, with
the same three rules section 3 states: absent is `null`, an unreadable or
unsupported token is an error rather than a null, and the writer re-reads and
hashes the bytes immediately before staging (`LAYOUT_DRIFT`,
`LAYOUT_UNREADABLE`, `LAYOUT_TOO_LARGE`).

### 8. Differential evidence (corpus v101)

No frozen oracle record is edited. The thirteen `composition-lock*` scenarios
are post-freeze **expectation-backed** (none has a pinned oracle record), so the
once-only supersession mechanism does not apply to them at all: a supersession
must name a scenario the pinned oracle covers, and refusing that is exactly what
the loader enforces. Each one therefore keeps its scenario id and receives a
**successor expectation record** authored from a real candidate run at v4, the
same way `user-config-matrix.fixed-posture` was replaced at v98 and v99:

- the eight `composition-lock` and `composition-lock-verify` records now bind
  the v4 payload (schema frame `v4`, no `profileDigest`);
- the five `composition-lock-build` records now report `schemaVersion = 4`.
  `composition-lock-build.undeclared-module` is the one byte-identical record
  of the thirteen: its refusal is decided before any payload is derived, so the
  only thing that changed for it is the scenario's `host` declaration;
- each scenario's literal `profileDigest` input is replaced by a declared
  `host` object (`hostVersion`, `renderer`, `layoutDigest`,
  `guidanceDigest`), because a v4 lock binds a Host composition and the harness
  is not one: it can only record what the scenario declares.

`security-permissions-matrix.fixed-posture` stays byte-identical, the frozen
oracle bundle is untouched, and the manifest, both corpus constants, both
digest-bound evidence lists, the sixteen adversarial fixtures and the
reachability ratchet move together at corpus version 101.

## Consequences

- The lock now names the binary version, the renderer, the declared layout,
  and the built-in guidance, all inside the one digest a user holds. A drift in
  any of them reports stale instead of being invisible.
- Every newly written lock is version 4 (§6), so an existing v1-v3 workspace
  reports `lock: stale (advisory)` until the owner runs `siralos lock`. The
  rewrite is explicit, as section 12 requires. Section 6 records why the
  profile key is gone rather than kept as a permanent null.
- A desktop composition over a terminal-written lock reports the advisory
  stale condition, truthfully: the recorded renderer is not the desktop's, and
  no command can currently produce a desktop lock (section 3). The desktop is
  presentation-only and gains no lock writer in this slice, because a
  composition-path write is exactly what section 12 forbids. This is a
  recorded limitation, not a pending implementation detail.
- ~~No corpus change: the composition subjects still construct v1 and v2 locks
  through the unchanged constructors, and the frozen v1 digests still match.~~
  **Superseded by §8**: the composition subjects construct version-4 locks now,
  and the thirteen affected scenarios carry successor expectation records at
  corpus v101.
- Item 4's "selected Host, stable shared guidance, declared desktop layout,
  renderer" clause is closed. The two-root reconstruction in the same item
  remains open, and ROADMAP status is otherwise untouched by this change.

## Alternatives rejected

- **Binding the personal prompt.** It would make two machines' locks
  incomparable, which is the one property the lock exists to provide.
- **Binding the scoped guidance text.** One workspace would then have two
  locks depending on which frontend ran, and the documented B2 acceptance
  (a `profile lock` lock verifying current in a scoped composition) would
  fail.
- **An optional renderer or guidance the writer never sets.** A field that
  production leaves null is dead weight in a schema whose whole value is that
  every bound field is checkable.
- **Recording the layout path instead of its digest.** It leaks a host path
  and makes the lock meaningless on another machine.
- **Reading the current renderer into the file but not the digest.** A
  consistent double-swap would verify as current, which is the failure mode
  ADR 0042 already rejected for builds.
- **A v3-only reader.** It breaks every existing lock instead of reporting the
  explicit stale condition.
- **Silent upgrade on read.** Forbidden by section 12.
