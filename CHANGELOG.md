# Changelog

Notable changes to Siralos, newest first. The workspace carries **one version
identity**: the manifest version, the release tag, and `siralos --version` are the
same number, and the release workflow refuses a tag that disagrees with it.

## Unreleased — the 1.0 surface

The version stays `0.0.0` (owner decision, 2026-12-15). The standalone Godot
plugin repository pins the core crate at `0.0.0`, and rather than coordinate a
cross-repository bump the owner decided the workspace version stays where it is;
the release workflow still refuses to publish a mislabelled tag. Everything below
is implemented and gated today, and the number does not change any of it.

### Added

- **Product-path installation-update proof** (2026-12-18, HEAD `8e7e3c7`).
  `npm run proof:installation-update` replaces the superseded 2026-11-30
  harness-swap script with the real product update path on a copied
  installation, workspace and isolated home: real `self install --entry`
  migration to the launcher entry, image store and generation-1 journal; a real
  `self build` receipt-bearing candidate; real `self activate --stage` through
  the launcher committing generation + 1 with current = candidate and
  rollback = old current while an old-image `--stdio` process stays alive; real
  launcher `self rollback`; narrow automatic rollback of a corrupt current
  image (one journal CAS, path-free stderr notice, clean JSON stdout); and
  unscoped thread auto-resume across the update after an old-image `--stdio`
  turn. A truncated candidate is refused before any journal change, a non-zero
  child exit never rolls back, and the copied workspace/config and repository
  status stay invariant. The Windows-only, opt-in proof passed 100 assertions in
  515.3 s (exit 0); its output separates product protocol from harness
  decisions. Install entry-write failure/retry, kill-point, thread-exclusion
  and `/self-rebuild` tests are cited, not re-run, by the proof and remain in
  the repository gate.

- **TUI rebuild-and-restart** (owner decision 2026-12-17/18).
  The TUI's `/self-rebuild` command (idle only; in the command catalog and
  `--help`; TUI only, `--stdio` refuses and stays open) rebuilds the running
  Siralos with the same build as `siralos self build`, activates a passing
  candidate with the same activation as `siralos self activate` (launcher
  journal generation + 1 with current=candidate and rollback=old current, or
  the legacy rename-aside swap), saves the conversation thread and releases
  its claim, restores the terminal, and opens the new build in the same
  terminal with the original arguments and inherited stdio (the old process
  waits and exits with its status). A failed build never attempts activation:
  it prints the path-free step/code report, leaves the durable failure record
  for the existing last-failure context segment, and reopens the last
  generation - the binary that was already running. A refused activation is
  treated the same way with the typed code. Unscoped threads auto-resume
  across the restart; no scoped-session persistence change; no live switch;
  desktop rebuild is deferred.

- **Durable conversation threads** (owner decision 2026-12-17,
  [ADR 0047](docs/adr/0047-conversation-thread-persistence.md)). Ordinary
  unscoped TUI and `--stdio` sessions now persist the exact provider-visible
  conversation (`SiralosApplication.history`: user/assistant messages, tool
  calls with present/omitted input, paired typed tool results) under
  `<state>/threads/v1/<workspace-fingerprint>/<authority-fingerprint>/` and
  auto-resume the active thread when workspace, authority, and provider route
  match. Schema 1 is strict bounded JSON (8 MiB cap, duplicate/unknown
  fields and variants rejected, 256-item / 1 MiB core limits and transcript
  pairing validated before seeding); unknown/newer schema stays in place,
  corrupt/oversized known-schema files are quarantined, and an atomic
  `create_new` claim guards resume (live/unverifiable owner blocks; dead
  owner's exact stale claim is removed once; invalid claims are never
  deleted). Saves use staged atomic digest CAS, refuse credential-shaped
  snapshots whole, and enforce 64 files / 64 MiB retention with protected
  files never evicted. Restore seeds conversation data only: system prompt,
  tools, policy, approvals, grants, and checkpoints are fresh, the transcript
  is read-only sanitized lines, and nothing is replayed or re-executed.
  `/new` is now a shared command that clears history, pending one-time
  approvals, and the failure ledger while keeping permissions/provider/model/
  checkpoints, and moves the active pointer so quitting does not resurrect
  the old thread. Scoped sessions, `/permissions`/`--permissions`, the
  desktop app, headless/`--print`, evaluation, harness, and health probes
  never read or save threads. Residuals: claims are advisory (not an OS
  lock), PID reuse conservatively blocks resume, and the staged-write
  check-then-rename window is unchanged. Desktop/scoped threads and thread
  pickers, `/threads`, `/resume`, titles, search, delete, and export are
  deferred; format and storage details are in
  [docs/development/THREADS.md](docs/development/THREADS.md).

- **Automatic launcher rollback** (2026-12-17,
  [ADR 0046](docs/adr/0046-automatic-launcher-rollback.md)). A launcher-owned
  installation now automatically restores its recorded rollback image when the
  current image cannot be launched at all: launcher validation fails (missing,
  non-regular/link, wrong length, wrong SHA-256; one transient read/open retry,
  never on a digest/byte mismatch) or the OS cannot spawn/exec the validated
  image after one transient retry. On trigger the launcher re-reads the journal
  (never undoing a newer concurrent state), validates and health-checks the
  rollback image, commits one journal compare-and-swap (generation + 1,
  current = rollback, rollback = null), writes a path-free notice to stderr
  (never stdout), and spawns the restored image with the original arguments,
  environment, stdio, and cwd. A non-zero child exit never rolls back, there is
  no launch-time health probe or startup-readiness handshake, failures are
  typed path-free refusals that leave the journal unchanged, and the consumed
  rollback slot prevents a loop. Explicit `self rollback` shares the same
  operation with unchanged output; legacy rename-aside entries stay
  explicit-only until migrated with `self install`.

- **Launcher-based self-update** (2026-12-16). The installed entry can be a
  stable `siralos-launcher` that starts the image named by a bounded
  installation journal under `~/.siralos/self/installations/<key>/`, with
  content-addressed images. `self activate` and `self rollback` write the
  journal in one compare-and-swap after a health check; the launcher falls back
  to the recorded rollback image when the current image does not validate, and
  handles an explicit `self rollback` without the current image starting.
  `self install` performs the one-time install or migration and refuses the
  running entry; activation and install garbage-collect unreferenced images.
  Legacy plain-binary entries keep the earlier swap. Journal writes are
  serialized within one process only; two simultaneous processes are not
  prevented from racing (disclosed).

- **Detached recovery attempt** (2026-12-16). `siralos recovery attempt --stage
  <dir> --detach` starts the attempt child without waiting, prints the report
  command and returns; a schema-v2 pending marker carrying the owner PID
  prevents a second attempt while an owner is alive. The child enforces the
  30-minute total deadline across verify, build, test and launch, kills its
  step tree on timeout or output cap, and writes the typed failure and report.

- **Read-only recovery preview** (2026-12-16). `siralos recovery preview --stage
  <dir> [--json]` shows a staged attempt without writing, installing or running
  anything: attempt count, latest attempt result, both the candidate-side
  manifest digest and the built artifact digest labeled, the generated report
  body labeled with the attempt it describes, and Keep eligibility from the same
  read-only checks `keep` uses (a stage Keep would refuse is still a successful
  preview naming the refusal code).

- **Recovery preview desktop view** (2026-12-17). The Windows desktop app (Read
  scope) has a "Recovery Preview..." button that opens a read-only preview with
  a typed stage path: attempts, latest result, both labeled digests, the labeled
  ledger report, generated report-file presence and Keep eligibility from the
  shared probe. No install action and no writes; it uses its own worker event,
  not the generic report flow.

- **Hardlink edit behaviour documented** (2026-12-15). Replacing a file with more
  than one hard link is allowed; the other names keep the old contents. The
  behaviour is now stated in SECURITY.md rather than left implicit.

- **Human-readable self-build failure log** (2026-12-15). A failed
  `siralos self build` now also writes `~/.siralos/self/last-failure.log` with
  the summary and the raw compiler tail, so the user can open it or copy it
  into a session; the path is printed only at a terminal. A successful build
  and `self failure --clear` remove it. The running binary is never touched by a
  failed build.

- **Apache-2.0 license** (2026-12-15). The repository now carries the Apache
  License, Version 2.0 in `LICENSE`, declares it in the workspace manifest and
  each crate, and states it in the README. This removes the release workflow's
  refusal to build an artifact for lack of a license.

- **The module recovery chain** (2026-11-30). `siralos recovery stage` copies
  the declared crate source and restores the known-good module bytes;
  `recovery verify` runs that artifact from its stored inputs; `recovery build`
  runs the declared `cargo-vendored/1` recipe offline and supervised,
  reproducing 888,410 bytes with SHA-256 `bb0e9c62…`; and `recovery attempt`
  runs verify, build, test and launch as a supervised child that appends one
  ledger record per completed step outside its build directory, refuses
  identical evidence without spending its budget, and stops after three
  attempts. `recovery report` renders the ledger as Markdown and JSON with no
  claim that lacks a record. `recovery keep` installs the verified artifact
  atomically across component, manifest, record and lock, restoring every target
  byte-identically on any handled failure; a process killed between two commits
  is not rolled back, because no cross-file journal exists, and the code says so.
  The detached attempt is described in its own entry above.

- **Self build and failure handoff** (2026-12-14). `siralos self build`
  builds the next binary into a staging directory, records the failing step,
  typed code and a bounded sanitized compiler tail on failure, and leaves the
  running binary untouched. The next session sees that failure as one bounded
  context segment, so Siralos can fix the source and rebuild; a successful
  build clears it and `siralos self failure --clear` dismisses it.

- **Self activate and rollback** (2026-12-14). `siralos self activate` swaps
  a health-checked candidate into the installed path by rename-aside and
  rename-in, never rename-over, keeping the previous image as the rollback
  copy and restoring it if the installed binary fails its health check.
  `siralos self rollback` restores that image and health-checks the result. A
  per-installation record tracks the swap; nothing is deleted, and a crash
  between the two renames is disclosed rather than claimed recovered.

- **Scoped Edit on Windows** (2026-12-14). A scoped session can grant exact
  files for editing; the permissions picker has an Edit column with the hard
  Edit-implies-Read invariant. Every edit is prepared as a one-time approval
  binding the file identity and the before and after bytes, writes a checkpoint
  before displacement, installs by quarantine and exclusive hard link, and
  removes only its own two temporary names through a disposition operation
  limited to the handles it created. A cleanup failure reports that the edit
  landed rather than claiming failure. The route is Windows-only and the Linux
  half remains open.

- **Scoped Edit preparation** (2026-12-02). A root-`Deny` `PathGrant` with
  exact-file allows, and a prepared-edit action that requires both the read
  policy and the grant, holds the target by handle with share-read only, binds
  path, file identity and before/after digests in a length-prefixed digest, and
  refuses to execute until the install half ships. Nothing is registered and no
  CLI path constructs it, so no file can change.

- **The installation update proof** (2026-11-30).
  `npm run proof:installation-update` copies a binary, workspace and isolated
  home into a temp root, health-checks a candidate through the existing verbs
  only, and proves the copied tree is byte-invariant across the check. It
  activates by rename-aside then rename-in with the previous binary retained,
  shows that an interrupted swap leaves exactly one complete binary, restores
  the previous bytes exactly, and refuses a truncated candidate before the
  first rename. The output names the product protocol and the harness decision
  separately, and no automatic restore is claimed because no journal exists.

- **The composition reconstructs identically in two roots** (2026-11-29).
  `npm run proof:outline-composition` stages the built artifact, its measured
  declared build and a private home in two isolated roots, runs `siralos lock`
  in each, and requires the two v4 locks to be byte-identical while
  `modules[0].digest`, `builds[0].output.digest` and the artifact digest all
  agree. A flipped declared-input byte refuses with `BUILD_INPUT_DRIFT` and
  leaves the lock unchanged; reverting restores the same lock. The product has
  no non-interactive lock-is-current verb, so the proof evidences idempotent
  re-derivation rather than a status line.

- **A two-root proof that the outline module builds identically** (2026-11-28).
  `npm run proof:outline-build` verifies the four input digests before any
  stage exists, pins the toolchain by release, commit and host, vendors the 36
  locked crates into two isolated roots and asserts the canonical manifests are
  equal, builds both offline with an empty `CARGO_HOME` and a path remap, then
  compares length, SHA-256 and bytes. Both roots produce 888,410 bytes with
  SHA-256 `bb0e9c62…`, equal to the digest recorded on 2026-11-26, and neither
  artifact embeds a build-host path. It fails closed on input drift, a wrong
  host, a vendor mismatch, a path-bearing artifact or a digest mismatch.

- **Lock schema v3 binds the Host composition** (2026-11-28). `siralos.lock`
  now records the Host version, the running renderer, the declared desktop
  layout digest, the built-in guidance digest and the Profile digest alongside
  the module and build identities, all inside the single lock digest. Older
  locks stay readable, verify against their own payload and report advisory
  staleness until an explicit rewrite migrates them. Personal guidance is
  deliberately not bound: the lock is shared across machines, and a
  machine-local file digest would make two machines' locks incomparable.

- **Windows command execution under a permission-only backend** (2026-11-28).
  `bash` now runs the exact approved invocation on Windows instead of refusing.
  A `CommandPlan` binds the command bytes, the resolved shell and argv, the
  canonical working directory, the resolved environment and the limits into the
  one-time approval digest with the task revision; the post-grant recheck
  re-resolves the shell and the environment and refuses on any change; the
  supervisor kills the child when either output cap is passed; and every
  decision appends a bounded audit record under the trusted state directory.
  Availability reports the truth - the launching account's filesystem and
  network access, and a kill of the direct shell child only - so no filesystem,
  network or process-tree isolation is claimed. Linux and macOS remain on the
  pinned Sandbox Runtime until its retirement slice, and the unapproved direct
  path still refuses. The differential corpus is unchanged because the harness
  builds the tool directly; SECURITY, AGENTS, ARCHITECTURE, README and ADR 0043
  carry the corrected claims.

- **`/cost` reports this session's provider-reported token usage**
  (2026-11-27). The command joins the product command vocabulary (24 entries)
  beside `/context` and `/tools`; the frozen core catalog and the differential
  corpus are untouched. It prints exact integer totals for input, output, and
  cached tokens, prints `not reported` for a dimension the provider never
  reported rather than a fabricated zero, and states `tokens, not currency`
  because the product carries no pricing table. The same change repaired the
  stdio turn accounting, so the stdio frontend harvests provider-reported
  usage like the TUI.

- **A declared build contract, lock v2, and drift-refusing lock writes**
  (2026-11-27). A module declaration may carry `[modules.<id>.build]`: a
  recipe id, the toolchain, the target, an ordered list of workspace-relative
  inputs with SHA-256 digests, and the expected output path and digest. The
  block is bounded and refused at load — unknown field, malformed digest,
  duplicate input, or an output that is also an input — and the lock records
  it as `schemaVersion = 2` beside the existing module identities. v1 locks
  keep loading with their digest unchanged. `siralos profile lock` re-reads
  and hashes the declared inputs and the output before writing and refuses a
  mismatch with `build drift: BUILD_INPUT_DRIFT <path>` or
  `BUILD_OUTPUT_DRIFT <path>`, leaving `siralos.lock` untouched; `/modules`
  shows the same verdict as an advisory `build: verified (advisory)` or
  `build: drift ... (advisory)` line.

- **Declarative module application** (owner-directed, 2026-10-20,
  [ADR 0040](docs/adr/0040-declarative-module-application.md)).
  Every `[modules.<id>]` entry is now desired state: `path` is required,
  `digest` may be omitted and resolved from the manifest, and deleting the
  entry is the removal operation. Declarations apply automatically at
  session startup (including headless/evaluation composition) and again on
  the new `/rebuild` command. Resolution precedes mutation; a broken entry
  is reported and skipped while healthy modules continue, a failed
  replacement keeps the previous working module, and spec-only ↔ component
  kind changes use the same stage-then-swap path. `/rebuild` applies module
  declarations only — never `[profile]`, `siralos.toml` writes, or
  `siralos.lock` writes. `siralos --profile-digest <dir>` prints the
  canonical profile approval digest.

- **The `status` component placement and the always-on strip row**
  (owner-directed, 2026-10-20,
  [decision 182 §6](docs/wayfinder/decisions/182-time-window-feed-module.md),
  [ADR 0039 §1/§6](docs/adr/0039-modular-terminal-ui-components.md)).
  A component declared with `placement = "status"` (the third and last
  value of the closed placement grammar) composes a line in a new bottom
  strip row of the main transcript view: no toggle, no model control —
  the row is host-composed from worker-staged panel snapshots, refreshed
  by a bounded 60 s host tick, and it appends a dimmed `staged {N}m ago`
  marker instead of presenting a ≥75 s old snapshot as current. The row
  renders nothing at all when no slot resolves, so untouched baseline
  frames stay byte-identical. The corpus moved to v92 with two new
  `time-window` strip subjects and a refreshed placement-refusal record;
  supersession and retirement evidence is re-stamped and printed in the
  audit; the frozen oracle bundle is byte-identical.

- **The `time.window` module feed** (owner-directed, 2026-10-19,
  [decision 182](docs/wayfinder/decisions/182-time-window-feed-module.md),
  [ADR 0039 §2](docs/adr/0039-modular-terminal-ui-components.md)).
  The closed feed enum opens its first moment-bearing feed: a pure
  clock calculator (declared windows with peak/off-peak verdict,
  exact countdown to the next boundary, UTC, holiday dates, honest
  lines when no wall clock is available, a bounded 400-day scan)
  requiring no capability. The TUI now refreshes panel reports on
  every `F2` entry instead of only when the view opens empty, so
  moment-bearing components cannot show an aged snapshot. The corpus
  moved to v91 with four new `time-window` subjects pinned by
  candidate-authored expectation records and a printed audit; the
  frozen oracle bundle is byte-identical. The first custom module
  (`deepseek-hours`) is a user artifact installed from a local
  folder and never committed to this repository.

- **Spec-only module enablement** (owner follow-up, 2026-10-19,
  [decision 182 §5](docs/wayfinder/decisions/182-time-window-feed-module.md)).
  A module whose manifest declares no component (pure data, like
  `deepseek-hours`) can now be enabled: the interactive enable path
  keeps the lifecycle in a hostless core `ModuleLifecycle` instead of
  requiring component bytes, with mirrored kind guards on add and
  enable. `/modules-activate` refuses spec-only modules with a typed
  message (`nothing to activate`) — there is no execution surface to
  bind. A missing module record on enable now reports a distinct
  `RECORD_NOT_FOUND` refusal instead of reusing the conflict wording.
  The pinned panel surface is unchanged; the corpus does not
  move.

- **Default mutation and execution tools** (owner-directed, 2026-10-13,
  [ADR 0038](docs/adr/0038-default-mutable-execution-tools.md)).
  `read`/`write`/`edit` are live behind their gates (containment,
  protected paths, atomic writers, auto-checkpoint, one-time
  digest-bound per-action approval with a live interactive prompt);
  `bash` reports typed `sandbox_unavailable` (no enforcing backend is
  pinned). File deletion stays unavailable and no undo surface is
  wired. The corpus moved to v85 with seven new `default-tools`
  subjects pinned by candidate-authored expectation records and a
  printed audit; the frozen oracle bundle is byte-identical.

- **Modular terminal UI components**
  ([ADR 0039](docs/adr/0039-modular-terminal-ui-components.md)).
  Declarative panels declared in workspace `.siralos/ui.toml`
  (protected behavioral configuration, host-written through the
  observed-byte + atomic-writer path) or contributed by installed
  modules (`[ui]` manifest section, lifecycle- and authority-gated
  with user ids winning conflicts). The host projects them into a
  tab bar plus 2x2 split drawn through the terminal sanitizer
  (`F2` toggles, `[`/`]` switch tabs; `/ui-list`, `/ui-add`,
  `/ui-edit`, `/ui-remove`, `/ui-preview`). Feeds reuse existing
  read-only surfaces and grant no new authority. The corpus moved
  to v86 with twelve new `ui-components` subjects pinned by
  candidate-authored expectation records and a printed audit; the
  frozen oracle bundle is byte-identical.

- **Checkpoint undo as a user operation**
  ([ADR 0038](docs/adr/0038-default-mutable-execution-tools.md)).
  `/undo` lists restorable checkpoints, `/undo <id>` and
  `/undo --last` restore `write`/`edit` preimages byte-exactly
  behind an explicit confirmation (target, bytes, digest shown
  first). Prepared, uncertain, conflicted, foreign-tool,
  protected, and escaping records refuse typed; only the addressed
  record's own unverifiable metadata or preimage blocks its
  restore (unrelated store content never disables a valid undo
  and is never repaired); undo-of-create stays
  unavailable (D5). The model gets no undo tool. The corpus moved
  to v87 with thirteen new `undo` subjects pinned by
  candidate-authored expectation records and a printed audit; the
  frozen oracle bundle is byte-identical.

- **Pinned `bash` enforcement** (Phase C of the same ADR 0038
  campaign). The production session prefers the enforcing backend
  over the pinned Sandbox Runtime (`0.0.70`) where its live canary
  passes — version-pinned resolution (never `--version`, which the
  CLI reports unreliably), per-execution offline settings
  (deny-all network, deny-root-re-allow filesystem grants around
  the workspace), argv-mode invocation, closed stdin, allowlist
  environment, bounded streams with explicit truncation flags, and
  timeout/cancel kill — and takes the honest host refusal
  otherwise, including all of Windows by construction. The corpus
  moved to v88 with four new `bash-executes` subjects pinning the
  runner mapping (success, nonzero exit, timeout, cancellation)
  through a deterministic stub backend, plus re-stamped guards;
  the frozen oracle bundle is byte-identical. Live enforcement
  rows (grandchild reaping, timeout/cancel kill, loopback denial,
  allowlist environment, closed stdin, workdir confinement) are
  `#[ignore]`d Unix tests that demand selection (`--ignored` under
  `SIRALOS_PROVE_SRT=1`) so an unrun check is never a green pass;
  CI installs the pinned distribution and runs the rows on the
  Linux gate and the macOS platform job, each proven row printing
  `PROVEN <row> platform=<os> srt@0.0.70=<version>`.

- **Headless mode.** `siralos --print "<prompt>" [--json] [--cwd <dir>]` answers
  one prompt with no interactive frontend, which is what makes scripted and CI
  use possible. The grammar refuses a repeated flag instead of silently taking
  the last one.
- **A documentation-truth gate** (`npm run check:docs-truth`): every
  repo-relative path token in a live document must resolve, every cited
  `npm run` script must exist, and milestone status may live only in the
  canonical status file.
- **A digest-bound supersession list** for the differential corpus, so a frozen
  reference record can be retired for a value that legitimately changed — with
  the reason, the decision, both record digests, and the retired value printed
  in the audit rather than edited out of the evidence.
- **An adversarial suite for that mechanism**
  (`npm run check:supersessions`): seven deliberately broken lists, each of
  which must stop the run with its named refusal.

### Removed

- **Legacy rename-aside self-update retired** (owner-approved, 2026-12-20).
  `siralos self activate` and `siralos self rollback` now refuse a plain entry
  without a launcher installation journal with the typed, bounded, path-free
  `SELF_ACTIVATE_INSTALLATION_UNMANAGED` / `SELF_ROLLBACK_INSTALLATION_UNMANAGED`
  failures, whose fixed detail tells the user to migrate once with `siralos
self install --entry <path>`. No staging, swap, restore, or installation
  record path runs. The legacy `record.rs` module, its `InstallationRecord` /
  `InstallationStatus` API, the legacy activation/rollback error codes, and
  the record-writer seam are removed, and legacy tests are replaced by
  refusal and migration coverage. Old `installation-<key>.json` files are
  never read or written and are left untouched on disk. One-time `self install
--entry` migration, launcher-owned content-addressed install/activate/
  rollback, automatic launcher rollback, and `/self-rebuild` on launcher-owned
  entries keep working; `/self-rebuild` on an unmanaged entry refuses and
  reopens the running executable.

- **Dead types and a test-only launcher helper are deleted** (owner-approved,
  2026-12-18). The unconstructed `projection/calibration.rs` module and its
  five types (`CalibrationSample`, `SegmentBytes`, `PerModelCalibration`,
  `PerSegmentFit`, `CalibrationReport`) are deleted, along with the two
  re-exported never-constructed types `SeededRandomSource` and
  `RuntimeArtifactRef` and their re-exports. The test-only
  `self_activate::initialize_launcher_installation` helper,
  `LauncherInstallSuccess`, and `SELF_ACTIVATE_INIT_INVALID` are retired; the
  callers now exercise the real `install_launcher` path.

- **Profiles are gone entirely** (2026-11-29, ADR 0045). The workspace profile
  document and its composition unit are deleted. The provider route moved into
  `~/.siralos/config.json`, so a workspace can no longer name a provider, model,
  credential, endpoint, protocol or replay flag; `[profile.context]` and
  `[profile.skills]` became top-level `context` and `skills`; and the
  `[profile]` table itself is refused with a migration message. `profileApproval`,
  `--profile-digest` and the profile digest in the lock are deleted,
  `siralos profile lock` is now `siralos lock`, and lock schema v4 no longer
  carries `profileDigest` while v1-v3 still verify and migrate on rewrite. The
  workspace document accepts exactly `[modules]`, `[context]` and `[skills]`;
  anything else fails closed, because a workspace that narrowed a capability to
  deny would otherwise silently run with more authority. The desktop layout is
  keyed by one host token with no profile dimension. Corpus moved to v101 with
  sixteen composition-profile scenarios retired and four `workspace-document`
  refusal records added.

- **Profiles are removed; the execution posture is compiled in** (2026-11-28).
  The sandbox profile selection, its seven built-in presets and their policy
  tables are deleted. Production never read them: the live authority was, and
  still is, one Host table — `workspace.read` Allow, `workspace.write` and
  `process.execute` Ask, the `outside.*` pair only in a scoped session, and
  `network.outbound`, `research.fetch`, Git inspection, Godot, reference and
  self inspection denied because no approval protocol exists for them. A
  `sandbox` section in `~/.siralos/config.json` is now refused as unknown.
  `SECURITY.md` had described `inspect` as a selectable read-only posture;
  that was false, and the contract now states what the binary does.

### Changed

- **Windows workspace fingerprints separate non-Unicode paths**
  (owner-approved, 2026-12-20). A Windows canonical workspace path that is
  not valid Unicode (it contains an unpaired UTF-16 surrogate) now uses a
  version 2 domain-separated SHA-256: the fixed ASCII tag
  `siralos.workspace-fingerprint.windows-utf16-v2` plus a NUL byte, then the
  path's exact UTF-16 code units, each as little-endian bytes. The old lossy
  hash mapped distinct such paths to the same text and fingerprint; valid
  Unicode Windows paths keep their existing version 1 SHA-256 byte-for-byte
  and Unix is unchanged. Fingerprints stay 64 lowercase hex digits, so the
  checkpoint and thread layouts, schemas, names, and validation do not
  change. Old version 1 store directories created on Windows for a
  non-Unicode path under the lossy hash cannot be automatically reattributed
  to version 2 because stored records do not retain the exact path; they are
  not mapped or migrated and no data is deleted. New checkpoints and threads
  for such a workspace use its version 2 directory; existing stores for
  Unicode paths remain addressable without change.

- **The TUI applies streamed text immediately with coalesced repaints**
  (owner-approved, 2026-12-19). The one-character-per-painted-frame reveal
  rule is replaced by a Claude Code-style coalesced renderer. Decoded,
  sanitized answer text is applied to the transcript as it arrives: complete
  lines commit on every newline and the incomplete line stays in
  `stream_tail`, still bounded by `MAX_STREAM_BYTES` with its truncation
  marker and status. Reasoning is applied immediately and trimmed to the
  newest `REASONING_BYTES` on a character boundary. One shared 16 ms
  leading-plus-trailing `RedrawThrottle` coalesces the sink, reasoning and
  loop-tick repaints to about 60 automatic frames a second: the first frame
  after a quiet period paints at once, bursts collapse to the latest state,
  and the last state is painted when the window closes. A handled key still
  paints its echo immediately. The reveal buffers/cursor, the typing pause,
  and the owed-text zero-timeout spin are removed; the idle loop always waits
  its normal 50 ms poll.

- **`siralos self install` requires `--entry <path>`** (owner-approved,
  2026-12-18). Omitting the flag is now a path-free usage error at argument
  parsing (exit 2) instead of defaulting the entry to the running executable,
  which `install_launcher` always refuses. Help text, SELF_UPDATE and README
  are updated; explicit `--entry` install and migration behavior is unchanged.

- **Credential and protocol validation agree across boundaries**
  (2026-11-27). An over-long `env:` credential name now reports the name-shape
  rule on the load path and the write path alike, instead of the derived
  whole-value byte bound on one and the name rule on the other; both message
  texts are unchanged. Both write boundaries also accept the legacy protocol
  aliases `openai-compatible` and `anthropic` and store the canonical
  spelling, so a value the loader reads back can no longer be one the writer
  refuses. The loader is unchanged, so existing configuration keeps applying.

- **The imperative module commands are removed and profile approval is
  profile-scoped** (owner-directed, 2026-10-20,
  [ADR 0040](docs/adr/0040-declarative-module-application.md)).
  `/modules-add`, `/modules-enable`, and `/modules-activate` are replaced by
  `/rebuild`; `/modules` remains a read-only declaration list. The
  `[profile] modules` field is accepted but ignored with a startup notice.
  `profileApproval` now binds the canonical parsed `[profile]` semantics
  instead of the whole file, so module declaration edits do not invalidate an
  approved profile. The legacy whole-file digest remains accepted while the
  bytes are unchanged; regenerate with `siralos --profile-digest <dir>` after
  the first module edit. The frozen core command catalog and differential
  corpus are unchanged.

- **The TUI footer is one observed row** (owner-directed, 2026-10-17,
  [decision 181](docs/wayfinder/decisions/181-single-row-footer.md)). The
  top header bar is removed and the bottom row carries
  `status | tps · tok · cache · ctx | provider / model`; every usage
  segment renders only when the provider actually reported it (a partial
  report renders nothing, never a fabricated zero). Round
  time is measured at the provider seam for live rounds (replay and
  fake observe tokens but never a fabricated wall time; the OpenAI
  streaming body asks for the usage frame), and the worker
  re-announces the header after each settled turn so no command is
  needed to see real numbers. The corpus moved to v89: the
  `tui-render` subject gains optional provider/model/metrics input
  and its expectation records are re-pinned from candidate output;
  the stdio frontend is byte-unchanged.
  Revision (owner-directed, 2026-10-18, decision 181): the row's
  layout is provider/model left and usage metrics flush right behind a
  single `|` separator, and the status segment — including "ready" —
  leaves the footer entirely; the pulsing liveness row above the input
  keeps carrying the working state. The corpus moved to v90 with the
  four `tui-render` expectation records re-pinned from candidate
  output and the guards re-stamped; the frozen oracle stays
  byte-identical.

- **The provider requests prompt caching** (owner-directed, 2026-10-18,
  [decision
  181](docs/wayfinder/decisions/181-single-row-footer.md) §6). The
  Anthropic message bodies — the named adapter and the generic protocol
  shim — attach deterministic `cache_control` breakpoints to the stable
  prefix (the system block, promoted to its one-block array form, and the
  penultimate message block; the trailing message is the round's volatile
  content and stays unmarked), so the footer's cache% reflects a real
  retrieval instead of an accidental one. The OpenAI-completions body
  carries the fixed literal `prompt_cache_key` (`"siralos"`), reversing
  the measurement-only refusal recorded in
  [decision
  102](docs/wayfinder/decisions/102-provider-interface-takeaways.md) §5.
  Identical conversations still assemble identical bodies; the neutral
  replay digest hashes the structured request and never the wire body, so
  existing recordings replay unchanged and the corpus needed no
  amendment.

- **The `godot-*` differential subjects are retired and the external
  plugin coupling is gone** (owner-directed, 2026-10-10, ADR 0037 option
  A executed). A new digest-bound retired-subjects list
  (`tests/differential/evidence/post-freeze/retirements.json`, sibling of
  the supersession list with its own adversarial guards) retires the 34
  pinned `godot-*` records; their scenario files, harness runners, the
  `siralos-godot` path dependency, and the CI plugin provisioning are
  deleted. The frozen oracle bundle is byte-identical. Frozen residue
  stays by design: the `godot` user-config keys, the `siralos:domain-abi`
  wire identity, and the fail-closed `/godot` CLI vocabulary.
- **The domain/plugin vocabulary is one noun: module** (owner-directed,
  2026-10-10, recorded in [ADR 0037](docs/adr/0037-module-composition-and-godot-decoupling.md)).
  The CLI speaks `/modules`, `/modules-add`, `/modules-enable`, and
  `/modules-activate`; install records live under `[modules.<id>]` with a
  folder-root `module-manifest.toml`. Workspace `siralos.toml` files still
  declaring `[plugins.<id>]` tables or a `[profile] plugins` selection must
  rename those keys — the old keys are refused as unknown fields.
  Versioned protocol identifiers, differential subject names, and the
  `godot-*` execution surface are unchanged; the corpus moved to v83 with
  two superseded CLI-vocabulary records, printed in the audit.
- **The `corpus_scenario` fuzz target is rewired to the extracted harness**
  (owner-directed, 2026-10-10). It now fuzzes the harness's own strict
  scenario gate through a minimal public entry point, and the scheduled
  assurance job provisions the pinned plugin checkout the harness build
  needs.
- **The duplicated freeze candidate record is gone** (owner-approved pinned-record
  amendment, 2026-10-10). The freeze evidence's `candidate.json` was
  byte-identical to its sibling `oracle.json`; the evidence loader now confirms
  both recorded digests from the retained copy alone, so the parity claim survives
  as the digests and the frozen audit.
- **The live repository is Rust-only.** The TypeScript implementation is archived
  as digest-bound historical evidence, and the differential harness runs in
  pinned mode against the frozen reference records.
- **The differential harness moved into its own excluded workspace**, so a bare
  `git clone` of the product builds without the external Godot plugin.
- **Documentation was rewritten for its readers.** `README.md` is the front door,
  `ARCHITECTURE.md` owns dependency layout, superseded documents moved to
  `docs/archive/`, and a completed entry-gate record moved there with them.

### Security

- A rejected `[modules.<id>]` declaration key is escaped before it reaches
  `/modules` or `/rebuild`, so a quoted newline in the key cannot forge a line
  in either view; the refused id is still named, and C1 controls are
  neutralized at the terminal boundary.
- The secret-hygiene gate now scans git-ignored files. The one exemption is named
  inside the gate rather than implied by ignore rules.
- Effects that cannot be enforced keep reporting a typed `unavailable` before
  approval, checkpoint creation, or spawn — the posture is unchanged, and the
  [stability contract](docs/development/STABILITY.md) freezes it.

## What a 1.x release does not promise

See the [stability contract](docs/development/STABILITY.md). It lists the frozen
surfaces and, just as deliberately, the things this project refuses to claim.
