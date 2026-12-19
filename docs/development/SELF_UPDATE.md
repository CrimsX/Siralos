# Self update: installation, activation, and rollback

Status: describes the `siralos self build`, `siralos self install`,
`siralos self activate`, and `siralos self rollback` commands and the
installation discipline they use. The implementation lives in
`crates/siralos-adapters/src/self_activate/mod.rs`, with the launcher journal
and content-addressed images in `self_activate/journal/mod.rs`, the launcher
selection and recovery in `self_activate/launch.rs`, the file, process, and
compare-and-swap seam in `self_activate/effects.rs`, and the legacy
installation record in `self_activate/record.rs`. The stable launcher
executable is the `siralos-launcher` binary target in `crates/siralos-cli`
(`src/launcher_bin/main.rs` and `src/launcher/mod.rs`), with the `self
install` presentation in `src/self_install/mod.rs`; the product binary
remains `siralos`.

## Commands

```text
siralos self install --entry <path> [--stage <dir>]
siralos self activate [--stage <dir>] [--installation <path>]
siralos self rollback [--installation <path>]
```

`self install` installs or migrates a stable-launcher entry and creates the
installation root, journal, and initial image. `self activate` takes one
successful `self build` stage and activates it over the entry: a
launcher-owned installation with a journal uses content-addressed images and a
journal compare-and-swap, while a legacy entry without a journal keeps the
rename-aside swap. `self rollback` restores the recorded rollback image the
same way.

`--stage` names the candidate stage explicitly; without it, activation uses
the most recently modified successful stage directory directly under
`<state>/self/`. `--installation` names the installation entry; without it,
(default: the running executable; when a launcher-owned image is running,
its own path under `<state>/self/installations/<key>/images/` identifies
the installation key so the command targets that journal and never falls
back to the legacy path) both commands use the running executable. `self
install` requires an explicit `--entry <path>` (there is no default entry;
the running executable is refused while running) and takes an optional
`--stage` for the initial image. Omitting `--entry` is a path-free usage
error. The flags are distinct:
`--stage` selects the candidate stage, `--installation` or `--entry`
selects the target executable, and `rollback` accepts only
`--installation`.

## `/self-rebuild`: close this session and open the result

`/self-rebuild` is the terminal TUI's rebuild-and-restart command (owner
decision 2026-12-17/18). It is listed in the TUI command catalog and in
`--help`; `/rebuild` keeps its existing meaning (apply module declarations)
and the two never alias. The command is TUI only: the `--stdio` frontend
answers with a refusal and stays open, and the desktop app has no rebuild
command (desktop rebuild is deferred pending a redesign). It is available in
ordinary unscoped sessions only: a scoped `/permissions` session refuses it,
because scoped sessions never persist a thread (ADR 0047).

The command runs only while the session is idle: no active model turn, no
unrevealed streaming text, and no trusted input modal waiting for the user.
Otherwise it prints the path-free line `self-rebuild is unavailable while a
turn is active` and the session stays open.

While the blocking attempt runs the loop shows `self-rebuild: building the
new Siralos...`, then `self-rebuild: activating the new Siralos...` after the
build passed.

1. **Build.** The frontend calls the same self-build adapter entry point as
   `siralos self build` (no build logic is duplicated): a stage under the
   trusted state directory, the pinned toolchain, the locked offline release
   build, the candidate fingerprint and health check, the durable
   last-failure record plus last-failure.log, and the context segment.
2. **Build failed.** Activation is never attempted. A path-free message names
   the failing step, the typed code and the detail and says the new Siralos
   failed to build. The thread snapshot is saved and its claim released via
   the worker join, the TUI tears down cleanly (terminal restored), the
   message is printed on the normal screen, and the last generation - the
   executable that was running before the rebuild - is opened in the same
   terminal with the original arguments and inherited
   stdin/stdout/stderr/environment/working directory; the old process waits
   for it and exits with its status. The failure record is already written,
   so the last-generation session receives the existing bounded
   self-build-failure context segment.
3. **Build passed.** The frontend calls the same shared activation function
   as `siralos self activate` with the explicit build stage: a launcher-owned
   installation publishes the candidate image, health-checks it at its final
   path, and commits one journal compare-and-swap with generation + 1,
   `current = candidate` and `rollback = old current`; a legacy entry runs the
   existing rename-aside swap and installation-record path. No check is
   weakened and a candidate is never activated unless the build passed.
4. **Activation refused or failed** (digest, health, version, journal CAS
   conflict, write failure, and every other typed refusal). Treated like a
   failed rebuild: the typed refusal is printed, the new build is never called
   active, a last-failure record with step `activation` is written, and the
   last-generation executable is opened after the same thread save, claim
   release and terminal teardown. A legacy rename-aside refusal can happen
   after the first rename (for example `SELF_ACTIVATE_RECORD_FAILED` after the
   candidate was installed): the previous image then remains at the run-tied
   `<installed>.rollback-<run-id>` name, and that file - not the candidate
   which may now sit at the installation path - is the last generation opened.
5. **Activated.** The executable to open is the new content-addressed image
   for a launcher-owned installation (its path is derived from the
   installation key - read from the running image path or the launcher
   entry's journal - and the candidate digest) and the switched entry path
   for a legacy installation. After the thread save, claim release and
   terminal teardown the path-free outcome message is printed, the executable
   is opened in that same terminal with the original arguments and inherited
   stdio/environment/working directory; only once the replacement process
   actually started is `siralos: new build is now running` printed (so a
   failed spawn never leaves that claim behind), the old process waits for it
   and exits with its status. A launcher entry waiting on the old image
   therefore propagates the same status.

Conversation continuity uses ADR 0047 unchanged. Before shutdown the frontend
sends a `FlushThread` worker command, which saves the same snapshot a settled
turn saves (rebound to the live provider route); joining the worker then
drops the `ThreadSession` and releases its claim. The flush answer's path-free
save notices, when there are any, are appended to the outcome message printed
after the terminal is restored, so a refused snapshot is not lost with the
alternate screen. The new process is an
ordinary unscoped TUI session and auto-resumes the active thread; the
transcript is restored read-only with fresh authority. There is no scoped
session persistence change, no new persistence, and no live switch: the old
loop breaks after one attempt, discards queued input, and never touches the
terminal again. The handoff starts exactly one replacement process and does
not retry or loop.

Terminal teardown on this path is an explicit, fallible
`TerminalGuard::restore`; if it fails, a path-free warning line is appended to
the same message so the outcome is not lost. Limits: desktop rebuild is
deferred; the command requires an unscoped terminal TUI and an idle session;
the old process is replaced once, and a build or activation failure always
reopens the exact executable that was running (a legacy refusal after the
first rename uses the run-tied rollback file that holds that previous image).

## Launcher-owned layout and journal

A launcher-owned installation keeps all of its state under one keyed root:

```text
<state>/self/installations/<key>/
  images/<sha256><EXE_SUFFIX>   content-addressed image files
  journal.json                  the bounded installation journal
```

Nothing else lives under that root. The key is the SHA-256 of the canonical
entry path: the parent directory is canonicalized without following the entry
file, the entry file name is kept, and the platform path bytes are hashed, so
two entries with the same file name in different directories do not share
state.

The journal is a strict bounded JSON document (at most 4096 bytes), schema 1,
kind `self-installation-journal`:

```json
{
  "schema": 1,
  "kind": "self-installation-journal",
  "installation_key": "<64 lowercase hex>",
  "generation": 2,
  "current": {
    "digest": "<64 lowercase hex>",
    "bytes": 123456,
    "version": "0.1.0",
    "run_id": "run-..."
  },
  "rollback": {
    "digest": "<64 lowercase hex>",
    "bytes": 123456,
    "version": "0.1.0",
    "run_id": "run-..."
  }
}
```

`rollback` may be `null`; `current` is always present. A slot stores only
the image digest, its exact byte length, its strict version, and its build run
id; no path is stored in the journal. The decoder rejects unknown fields,
duplicate object members (including duplicate `current`, `rollback`, or slot
fields), bad digests, a bad installation key or key mismatch with the lookup
entry, invalid versions or run ids, zero or oversized byte lengths, generation
zero, and documents over 4096 bytes. Encoded bytes contain only those named
fields.

A slot's byte length is nonzero and at most 1 GiB. Build candidates remain
bounded by the 256 MiB self-build artifact bound and receipt; a launcher-
managed current or rollback image may be a larger installed executable (for
example a debug build being migrated).

### Journal compare-and-swap

There is no OS file lock (the pinned standard library has no stable file-lock
API, and no new unsafe is added). Writers serialize with the existing atomic
staged-write compare-and-swap on the journal bytes: the new journal is staged
beside `journal.json`, and the commit replaces the target only when its bytes
still hash to the digest the writer observed (`commit_if_digest`), or only
when it is still absent (`commit_if_absent`). A writer that loses the race
gets a typed conflict refusal (`SELF_ACTIVATE_JOURNAL_CONFLICT`,
`SELF_ROLLBACK_JOURNAL_CONFLICT`, `SELF_LAUNCH_JOURNAL_CONFLICT`, or
`SELF_INSTALL_JOURNAL_CONFLICT`) and the old journal remains intact and
complete; it does not overwrite a change its check observed. Within one
process, commits are additionally serialized by a process-local mutex so two
threads racing on the same observed bytes always produce one winner and one
typed conflict. Across processes the existing `atomic.rs` staged primitive is
the authority and retains its documented advisory pathname window between
the digest/absence check and the rename; a stronger identity-bound commit
primitive would require an OS file lock or unsafe code that the pinned 1.85
standard library and the no-new-unsafe rule exclude. A staged-write failure
leaves the old journal intact and is a typed write failure.

## Stable launcher

The entry of a launcher-owned installation is the launcher executable, never a
candidate image. On an ordinary launch the launcher:

1. resolves the trusted state directory, canonicalizes its own entry path, and
   computes the installation key;
2. reads and strictly validates `journal.json` for that key (missing,
   oversized, or invalid is a typed path-free refusal; nothing is spawned and
   the legacy rename-aside path is never entered);
3. validates the recorded `current` image at
   `images/<digest><EXE_SUFFIX>`: a regular file that is not a symlink or
   reparse point, with the exact recorded byte length and a SHA-256 equal to
   the recorded digest. A transient read or open error is retried once; a
   missing or non-regular image, a wrong byte length, or a digest mismatch is
   invalid immediately and is never retried;
4. spawns the validated image with the forwarded arguments, inherited
   environment, inherited stdio, and inherited working directory, propagating
   the child's exit status. On Unix it uses process replacement (`exec`) where
   standard; an `exec` failure returns and permits the automatic rollback
   below. For the validated current image, a transient spawn or exec failure is
   retried once immediately before it is treated as a spawn failure.

A non-zero child exit never triggers a rollback: the child's exit status is
propagated and the journal is untouched. There is no time window, crash
counter, launch-time health probe, or startup-readiness handshake. On Windows
the launcher starts its child with `CREATE_NO_WINDOW` when stdio is not an
interactive terminal, so a launcher started without a console cannot allocate
a visible console for the child; an interactive launch keeps the inherited
console. Launcher refusals are typed codes with fixed path-free details on
stderr. An image present in `images/` but not named by the journal is never
selected.

### Automatic rollback

Automatic rollback triggers only when the current image cannot be launched at
all: its launcher validation fails (step 3 above), or the OS cannot spawn or
exec the validated current image after the one immediate transient retry. It
never triggers because a child exited non-zero (a user quit, provider failure,
cancellation, or denied command), and there is no launch-time health probe on
every launch. When it triggers, the launcher:

1. re-reads the journal and proceeds only if the failed image is still the
   recorded `current` at the observed generation and slot identity. If another
   activation or rollback changed the journal, it does not undo the newer
   state: it selects and launches the new state once or refuses typed and
   path-free;
2. validates the recorded `rollback` image at its content-addressed path with
   the same validation and one-retry rule;
3. health-checks that rollback image at its content-addressed path
   (`--version`, `--help`, and one headless `--print hello --json` turn in an
   isolated workspace and home under `<state>/self/health/<run-id>/`) and
   requires the reported version to match the journal slot;
4. commits exactly one journal compare-and-swap with generation + 1,
   `current = rollback`, and `rollback = null`; there is no pending phase, no
   image rename, and no second journal write;
5. writes the path-free notice to stderr and spawns the restored image with
   the original arguments, environment, stdio, and working directory,
   propagating its exit status.

The successful notice is always on stderr and never on stdout, so headless
JSON output stays clean:

```text
siralos: automatic rollback: restored version <v> (sha256 <digest>) because the current image could not be started
```

A rollback image that is missing, fails validation, fails its health check, or
reports the wrong version leaves the journal unchanged, spawns nothing, and
returns a typed path-free refusal; `current` stays recorded and explicit
`self rollback` remains available. A lost commit race
(`SELF_LAUNCH_JOURNAL_CONFLICT`) is not retried against the changed journal (at
most one re-read of the journal per launch). A journal write failure
(`SELF_LAUNCH_JOURNAL_FAILED`) leaves the old journal and spawns nothing. The
rollback slot is consumed by the commit, so there is no loop: if the restored
image fails to spawn after the commit, the launcher reports
`SELF_LAUNCH_SPAWN_FAILED` and does not roll back again. A kill before the
commit leaves the complete old journal and the next launch retries; a kill
after the commit leaves `current = rollback` with no rollback slot and the
next launch spawns the restored image.

Automatic rollback applies only to launcher-owned installations with a valid
journal. Legacy rename-aside installations remain explicit-only until migrated
with `self install`, and a missing or invalid journal never falls back to the
legacy path. Journal schema stays 1 with no format change; no OS lock is added
and the cross-process compare-and-swap residual above remains. The explicit
`self rollback` body and automatic rollback share one rollback operation
taking an optional expected failed current (generation and slot): explicit
`self rollback` passes none, while automatic rollback passes the observed
failed slot.

### Launcher-owned recovery

The launcher recognizes the exact explicit command line `self rollback`.
That command line uses the shared rollback operation without an expected
failed current, and it does not need the `current` image to exist or validate:

1. read and validate the journal for its own entry key;
2. refuse with `SELF_LAUNCH_ROLLBACK_MISSING` when no rollback is recorded;
3. validate the recorded rollback image (regular non-link file, exact byte
   length, matching SHA-256) and health-check it at its content-addressed image
   path (`--version`, `--help`, and one headless `--print hello --json` turn
   in an isolated workspace and home under `<state>/self/health/<run-id>/`);
4. commit generation + 1 with `current = rollback` and `rollback = null`
   through the journal compare-and-swap.

A health failure is `SELF_LAUNCH_HEALTH_FAILED` and leaves the journal
unchanged; a lost commit race is `SELF_LAUNCH_JOURNAL_CONFLICT`; a write
failure is `SELF_LAUNCH_JOURNAL_FAILED`. Any other argument list is forwarded
to the selected image as an ordinary launch, even if the arguments contain
`self` and `rollback` plus extra flags.

## Pointer-based activation and rollback

When the target entry has a valid installation journal, `self activate`
verifies the stage receipt and candidate bytes exactly as below, then:

1. copies the candidate into `images/<digest><EXE_SUFFIX>` exclusively: a
   content-addressed image is created only when absent, an existing image is
   reused only when its exact byte length and SHA-256 match, and an existing
   object with different bytes or digest is refused without overwriting it;
2. health-checks the candidate at its final image path (`--version`,
   `--help`, and one headless `--print hello --json` turn in
   `<state>/self/health/<run-id>/workspace` with its own home), requiring the
   reported version to match the receipt;
   the publish first copies the candidate into a unique exclusive temporary
   sibling under `images/`, verifies its digest and byte length, and publishes
   it to the content-addressed path with a no-replace rename; a failed copy
   removes its partial temporary and never reaches the digest path, an
   existing matching image is reused without copying, and an existing
   mismatched object is refused without overwrite;
3. atomically replaces the journal with generation + 1 through the
   compare-and-swap, setting `current` to the candidate and `rollback` to the
   previous `current`;
4. collects unreferenced images (see Cleanup).

There is no pending phase, no image rename, no installed-path health check
after the write, and the entry is never modified. A failure before the commit
leaves the journal unchanged. After the commit, the next ordinary launch
validates and selects the new `current` image.

When a launcher spawns a recorded image, that image process derives its
installation key from its own path under `<state>/self/installations/<key>/
images/<digest><EXE_SUFFIX>`. A default `self activate` or `self rollback`
run through a launcher entry therefore targets that journal without needing
`--installation`, and an image path whose journal is missing or invalid is a
typed state refusal that never enters the legacy rename-aside path.

`self rollback` for a launcher-owned entry reads the journal, refuses
`SELF_ROLLBACK_MISSING` when no rollback slot is recorded, validates the
recorded rollback image (missing, non-regular, wrong length/digest are typed
refusals), health-checks it at its content-addressed image path, and commits
generation + 1 with `current = rollback` and `rollback = null`. A health
failure or a commit conflict/failure leaves the journal unchanged.

## Stable launcher installation and migration

`siralos self install --entry <path> [--stage <dir>]` performs the one-time
launcher installation or migration. `--entry` is required: omitting it is
refused at argument parsing with the path-free usage error
`` `self install` requires `--entry <path>` `` before any state or path
resolution. The command:

- It reads the launcher binary beside the running executable
  (`siralos-launcher<EXE_SUFFIX>`) and refuses an invalid launcher source.
- It refuses to overwrite an entry that is the running executable
  (`SELF_INSTALL_ENTRY_RUNNING`), before writing any state.
- It chooses the initial image from the explicit `--stage` candidate (verified
  against its receipt), otherwise the existing legacy entry bytes, otherwise
  the latest successful build stage, otherwise the running executable. The
  initial image is published content-addressed and health-checked at its final
  image path; a stage candidate must report its receipt version.
- A fresh installation commits generation 1 of the journal exclusively and
  then writes the launcher binary into the entry atomically, streaming a
  unique sibling (linked when the source is on the destination volume,
  otherwise streamed) into place; the entry's bytes become the launcher. A crash
  after the journal write and before the entry write leaves a working legacy
  entry and a complete journal; re-running `self install` completes the entry
  write idempotently. An entry that already holds the launcher but has no
  journal is refused rather than recorded as an image pointer.
- A completed installation is idempotent: a second `self install` validates
  the journal's current image, sees the entry already holds the launcher, and
  reports `already installed` without rewriting the journal.
- It collects unreferenced images and reports any delete failures truthfully.

Legacy entries without a journal keep the existing rename-aside activation and
rollback path below unchanged until they are migrated by `self install`.
Detection is the presence of a valid journal for the entry key; an unreadable
or invalid journal at that path is a typed state refusal and never falls back
to the rename-aside path.

## Legacy activation order (entries without a journal)

1. Read and validate the stage's `self-build.json`: schema 1, kind
   `self-build`, status `ok`, a bounded run id, a candidate digest, a strict
   numeric version, and a candidate byte length within the artifact bound.
2. Re-hash the candidate binary in `<stage>/build/release/` without loading it
   whole. Refuse with a typed digest mismatch when either the digest or the
   byte length disagrees with the receipt.
3. Health-check the candidate with `--version`, `--help`, and one headless
   `--print hello --json` turn in `<state>/self/health/<run-id>/workspace` with
   its own home directory. The reported version must match the receipt. This
   check happens before any rename, as do the receipt, digest, installation,
   and existing-record checks.
4. Copy the candidate beside the installed executable under the unique name
   `<installed>.staged-<run-id>`, hashing the copied bytes and verifying they
   match the receipt. Every move refuses an existing destination atomically:
   Windows uses the audited no-replace native rename and Unix publishes an
   exclusive hard link then unlinks the source. A staged candidate left by a
   failed activation is kept under its unique name.
5. Write the bounded installation record under
   `<state>/self/installation-<installation-key>.json` with status `pending`,
   naming the run, the installation key, the rollback image, and its digest.
6. Rename the installed image aside to `<installed>.rollback-<run-id>`, then
   rename the staged candidate into the now-absent installed path. No rename
   ever targets an existing file.
7. Re-hash and health-check the installed path (both run on every swap, even
   when the digest disagrees). When either check fails, move the candidate aside
   to `<installed>.failed-<run-id>` (kept for inspection), rename the rollback
   image back into place, and verify the previous digest before claiming the
   previous installation is back. The typed failure says `the previous
installation is back`; a failed restore reports
   `SELF_ACTIVATE_RESTORE_FAILED` and records `inconsistent`. A record update
   that cannot be written on any outcome is reported as
   `SELF_ACTIVATE_RECORD_FAILED` (or `SELF_ROLLBACK_RECORD_FAILED`) with a
   detail naming both the observed outcome and the failed record update, never
   silently discarded.
8. On success, update the record to `activated` and report both the installed
   candidate digest and the previous image digest. The previous image remains
   at the rollback name; it is never deleted by a later activation.

## Legacy rollback order

1. Read and validate the installation's own record under its installation key.
   A missing record (including another installation with the same file name in a
   different directory), a missing recorded rollback image, a target whose file
   name differs from the recorded installation, an invalid or non-regular image,
   or an image whose bytes do not match the recorded digest are refused with
   typed codes; in particular a missing rollback image is
   `SELF_ROLLBACK_MISSING`.
2. Health-check workspace preparation and write the record with status
   `rollback_pending` before the first rename.
3. Rename the current image aside to `<installed>.failed-<run-id>` when it
   exists, keeping it for inspection, then rename the rollback image into the
   installed path. When the installed path was already absent, only the
   rollback image is renamed into place.
4. Health-check the installed path. On success update the record to
   `rolled_back`. On failure, move the failed rollback image aside to
   `<installed>.failed-rollback-<run-id>`, restore the current image when one
   existed, and report a typed health failure; failed images are never deleted.

## Swap discipline measured on Windows

| Operation while the executable is running                           | Result                                                  |
| ------------------------------------------------------------------- | ------------------------------------------------------- |
| Rename a candidate over the running image                           | Refused: access denied (`PermissionDenied`, OS error 5) |
| Rename the running image aside                                      | Succeeds                                                |
| Create a new file at the old path after the aside rename            | Succeeds                                                |
| Delete the running image, or its renamed-aside name, until it exits | Refused: access denied (`PermissionDenied`, OS error 5) |
| Rename the running image back into place                            | Succeeds                                                |
| Rename over a file that is not running                              | Succeeds                                                |

The legacy swap therefore never renames over a file and never deletes the
running image: it stages the candidate beside the installation, moves the
installed image aside to a rollback name tied to the run, and renames the
staged candidate into the absent path. The same rename-aside discipline
restores a previous image and performs a legacy rollback. Every move refuses an
existing destination atomically: on Windows the seam calls the audited
`NtSetInformationFile` rename with replacement disabled on retained source and
parent-directory handles; on Unix it publishes an exclusive hard link, which
fails when the destination exists, and then unlinks the source. A process
killed inside that Unix two-step move can leave both names, each holding the
complete bytes, and a failed source unlink likewise leaves both complete names
and refuses the move. A launcher-owned installation never performs these image
renames: its images are content-addressed and never overwritten, and the launcher
entry is never replaced by activation or rollback.

## Legacy installation record

The legacy record is a bounded JSON document (at most 4096 bytes) under
`<state>/self/installation-<installation-key>.json`, never beside the
executable, which may be read-only. One record exists per installation. Its
fields are:

```json
{
  "schema": 1,
  "kind": "self-installation",
  "status": "pending",
  "run_id": "run-...",
  "installation_key": "<sha256>",
  "candidate_run_id": "run-...",
  "candidate_digest": "<sha256>",
  "candidate_version": "<major.minor.patch>",
  "rollback_image": "<installed file name>.rollback-<run-id>",
  "rollback_digest": "<sha256>",
  "installed_file": "<installed file name>"
}
```

Statuses are `pending`, `activated`, `restored`, `inconsistent`,
`rollback_pending`, `rolled_back`, and `rollback_reverted`. The record
reader bounds the bytes and validates the schema, kind, status, run ids,
digests, installation key, version, and single-component file names; it
refuses a malformed record or a record whose key differs from the lookup key
rather than interpreting it. Launcher-owned installations do not use this
record.

## Crash windows

Launcher-owned installations have no pending phase. The journal is replaced by
one atomic compare-and-swap: a process killed before the replacement leaves a
complete old journal, and a process killed after it leaves a complete new
journal; there is no state in which the journal is partial. An image published
before a failed or interrupted activation is unreferenced and collected by a
later activation or install. A process killed while writing the launcher entry
after a fresh `self install` journal commit leaves the working legacy entry
and a complete journal; re-running `self install` completes the entry write.
The entry of an installed launcher-owned installation is never replaced by
activation or rollback.

Legacy entries retain their disclosed crash window: a process killed between
the two renames, or after the second rename but before the installed health
check and record update, leaves the `pending` record and the images where the
kill left them; the next invocation does not recover that state automatically
and no automatic-recovery claim is made. The record lets an operator inspect
what was in flight, and `self rollback` can restore a recorded rollback image
explicitly when it is still present. A kill during legacy rollback is likewise
left as `rollback_pending` for inspection.

## Image collection

Activation of a launcher-owned installation and `self install` collect
content-addressed images after the journal commit: only the images referenced
by the new journal (`current`, and `rollback` when present) are kept. Other
content-addressed image files (`<64 lowercase hex><EXE_SUFFIX>`) and stale
publish temporaries (`.<image name>.partial-<digits and dashes>`) are deleted.
Any other file in `images/` (for example an unrelated note) is left untouched.
An unreferenced non-regular content-addressed or temporary entry (a directory
or link) is left in place and counted as a failed removal.
A delete that fails is reported truthfully in the activation or
install summary and is retried by a later activation or install; on Windows
deleting an image that is currently running is refused by the OS, so a running
unreferenced image is skipped and reported rather than claimed removed. A
pass whose image directory cannot be listed reports that cleanup could not be
checked. Legacy installations keep their older run-tied rollback and failed
images; no cleanup deletes a legacy image, and the running image is never
deleted while it runs on Windows.

## Build failure log

A failed `siralos self build` leaves two files under `<state>/self/`. The JSON
`last-failure.json` holds the sanitized record the next session sees as context.
Beside it, `last-failure.log` is the human-readable log: the failing step and
code, the fixed detail, the run, and the compiler output as emitted, host paths
included. It exists for the person at the terminal, who can open it or copy the
error into a session; the terminal prints its path only when stderr is a
terminal, so agent-facing output stays path-free. A successful build and
`siralos self failure --clear` remove both files. Nothing is activated or
replaced when a build fails: the binary that is running is the last good one.

## Typed refusals

Activation uses `SELF_ACTIVATE_STAGE_INVALID`, `SELF_ACTIVATE_STAGE_NOT_FOUND`,
`SELF_ACTIVATE_RECEIPT_INVALID`, `SELF_ACTIVATE_CANDIDATE_INVALID`,
`SELF_ACTIVATE_DIGEST_MISMATCH`, `SELF_ACTIVATE_HEALTH_FAILED`,
`SELF_ACTIVATE_VERSION_MISMATCH`, `SELF_ACTIVATE_INSTALLATION_INVALID`,
`SELF_ACTIVATE_STATE_INVALID`, `SELF_ACTIVATE_STATE_FAILED`,
`SELF_ACTIVATE_STAGE_FAILED`, `SELF_ACTIVATE_ROLLBACK_EXISTS`,
`SELF_ACTIVATE_SWAP_FAILED`, `SELF_ACTIVATE_INSTALLED_HEALTH_FAILED`,
`SELF_ACTIVATE_INSTALLED_DIGEST_MISMATCH`, `SELF_ACTIVATE_RESTORE_FAILED`,
`SELF_ACTIVATE_RECORD_FAILED`, `SELF_ACTIVATE_IMAGE_INVALID`,
`SELF_ACTIVATE_IMAGE_FAILED`, `SELF_ACTIVATE_JOURNAL_FAILED`, and
`SELF_ACTIVATE_JOURNAL_CONFLICT`.
Rollback uses `SELF_ROLLBACK_MISSING`, `SELF_ROLLBACK_STATE_INVALID`,
`SELF_ROLLBACK_TARGET_MISMATCH`, `SELF_ROLLBACK_IMAGE_INVALID`,
`SELF_ROLLBACK_DIGEST_MISMATCH`, `SELF_ROLLBACK_INSTALLATION_INVALID`,
`SELF_ROLLBACK_STATE_FAILED`, `SELF_ROLLBACK_SWAP_FAILED`,
`SELF_ROLLBACK_RESTORE_FAILED`, `SELF_ROLLBACK_HEALTH_FAILED`,
`SELF_ROLLBACK_RECORD_FAILED`, `SELF_ROLLBACK_JOURNAL_FAILED`, and
`SELF_ROLLBACK_JOURNAL_CONFLICT`. Launcher selection and recovery use
`SELF_LAUNCH_STATE_UNAVAILABLE`, `SELF_LAUNCH_JOURNAL_INVALID`,
`SELF_LAUNCH_IMAGE_INVALID`, `SELF_LAUNCH_ROLLBACK_MISSING`,
`SELF_LAUNCH_HEALTH_FAILED`, `SELF_LAUNCH_JOURNAL_CONFLICT`,
`SELF_LAUNCH_JOURNAL_FAILED`, and `SELF_LAUNCH_SPAWN_FAILED`. Installation
uses `SELF_INSTALL_ARGUMENT_INVALID`, `SELF_INSTALL_ENTRY_INVALID`,
`SELF_INSTALL_ENTRY_RUNNING`, `SELF_INSTALL_ENTRY_FAILED`,
`SELF_INSTALL_LAUNCHER_INVALID`, `SELF_INSTALL_STAGE_INVALID`,
`SELF_INSTALL_RECEIPT_INVALID`,
`SELF_INSTALL_CANDIDATE_INVALID`, `SELF_INSTALL_DIGEST_MISMATCH`,
`SELF_INSTALL_HEALTH_FAILED`, `SELF_INSTALL_VERSION_MISMATCH`,
`SELF_INSTALL_IMAGE_INVALID`, `SELF_INSTALL_IMAGE_FAILED`,
`SELF_INSTALL_STATE_INVALID`, `SELF_INSTALL_JOURNAL_CONFLICT`, and
`SELF_INSTALL_JOURNAL_FAILED`.

Automatic launcher rollback uses the same `SELF_LAUNCH_*` codes:
`SELF_LAUNCH_IMAGE_INVALID`, `SELF_LAUNCH_ROLLBACK_MISSING`,
`SELF_LAUNCH_HEALTH_FAILED`, `SELF_LAUNCH_JOURNAL_CONFLICT`,
`SELF_LAUNCH_JOURNAL_FAILED`, and `SELF_LAUNCH_SPAWN_FAILED`. Its success
notice is the path-free stderr line above; failure lines are the typed code
and fixed path-free detail only.

## Product-path installation-update proof

`npm run proof:installation-update` is the opt-in, Windows-only Phase 8 item 6
proof; it is not part of `npm run check` and uses no network (the isolated
home selects the deterministic fake provider). On 2026-12-18 at HEAD
`8e7e3c7` the rewritten proof passed 100 assertions in
515.3 s (exit 0). The previous 2026-11-30 harness-swap script is
superseded: its rename-aside/rename-in activation was a harness decision, not
the product update path.

The proof builds `siralos` and `siralos-launcher` from this tree into a fresh
temp debug-profile target directory (debug info and incremental off,
1.65 GiB, 119.0 s) and removes that cache after copying.
Under the temp root it keeps a copied plain `siralos.exe` entry, a copied
workspace and an isolated home; the repository's target binaries and user
config are never used. Real `self install --entry <copy>` migrates the plain
entry to the launcher binary, content-addressed image and generation-1 journal
(the running-entry refusal is checked first and writes no state). Health
through the launcher entry uses `--version`, `--help` and one headless
`--print hello --json` turn; the whole copied installation, workspace and home
is entry-for-entry byte-identical before and after that check. The harness
pre-creates the empty `.siralos/checkpoints` directory the product creates on a
first session (a separate state-control run proves that behavior), so the
snapshot measures the health path rather than first-run initialization.

Real `self build --stage <dir>` produces the receipt-bearing release candidate
(189.1 s). Real `self activate --stage` run through the launcher
entry (no `--installation`) commits journal generation + 1 with current =
candidate digest and rollback = old current, while an old-image `--stdio`
process stays alive; the entry bytes are unchanged, and a launch with the old
rollback image moved aside still succeeds, proving selection of the candidate.
Real launcher `self rollback` restores and health-checks the old image.
Re-activation followed by corrupting the current image triggers the narrow
automatic rollback: exactly one journal CAS (generation + 1, current = old,
rollback = null), the exact path-free stderr notice, clean one-record JSON
stdout, and the restored image running. A truncated candidate is refused with
`SELF_ACTIVATE_DIGEST_MISMATCH` before any journal or tree change, and a
non-zero child exit never triggers a rollback.

Conversation continuity is the accepted ADR 0047 slice: an unscoped `--stdio`
session saves a turn to `threads/v1`, its thread survives activation
byte-identically, and a new process on the updated build auto-resumes the
transcript (`You: hello`) before continuing to four items; headless
`--print` leaves the thread tree byte-identical. Scoped and headless exclusion,
the install entry-write failure/retry, kill points and `/self-rebuild`
close-and-open semantics are covered by
existing tests that the proof cites by source presence only (it does not
re-run them; they run in `npm run check`). Desktop, evaluation, harness and
health-probe exclusion remain as specified by ADR 0047 and the repository gate.

The output separates the product protocol — the real `self` commands, the
launcher journal and rollback path, the existing health verbs and thread
auto-resume — from the harness decisions: temp layout, source copies, the
debug-profile build, all digest/byte snapshots, the truncated candidate,
moving the old image aside, corrupting the current image, and the citation
list.

## Tests

Hermetic tests in `crates/siralos-adapters/src/self_activate/tests.rs` inject
an in-memory file and process seam for the legacy success path, candidate
health failure, installed health failure with restore, failed restore, staging,
state and swap write/rename failures, record update failures on both success and
failure paths, rollback success, rollback health failure with revert, missing
and mismatched rollback images, another installation with the same file name,
crash-window rollback with an absent installation, retained older rollback
images, collision and malformed-record refusals, the latest-stage default
through the injected seam, a real filesystem swap on a temporary directory,
and a Windows-only real test of a running system-copy image whose rename-over
and deletion are refused.

The journal codec tests in `self_activate/journal/mod.rs` cover round-trip,
bounds, unknown fields, duplicate members, bad digests/keys/versions/run ids/
generations, and the absence of path fields in encoded bytes. The hermetic
automatic-rollback tests in the `self_activate` launch test module cover every
validation trigger (missing, non-regular/link, wrong length, wrong digest),
the spawn-failure trigger, one retry for transient validation and spawn errors
versus no retry for a digest mismatch, non-zero child exit propagation without
rollback, rollback missing/validation/health/version failures with no commit
and no spawn, concurrent activation superseded or CAS conflict without undoing
newer state, write failure, kill points around the commit, no-loop rollback
spawn failure, generation increment, and path-free notices. The real-
filesystem tests in `self_activate/pointer_tests.rs` cover exclusive image
publish, digest verification, identical-content reuse, mismatched-object
refusal, failed-copy partial cleanup and retry, launcher current selection and
automatic rollback commit (never selecting an unreferenced image), two
concurrent journal commits with one winner and one typed conflict, failed
writes leaving the old journal, complete old or new journals at kill points,
pointer activation/rollback and every pre-commit failure leaving the journal
unchanged, activation/rollback started from an image path using the journal
and never legacy, launcher-owned recovery without the current image,
install/migration/repair/idempotence/running-entry refusal, image collection
with truthful delete failures and non-regular leftovers, and the unchanged
legacy rename-aside path.

The `/self-rebuild` decisions are pinned by hermetic fake build/activation
seams in `crates/siralos-cli/src/interactive/self_rebuild.rs` (idle guard before
`begin_turn`, direct-dispatch busy refusal, build failure without activation,
original-argument and last-generation relaunch including the run-tied legacy
rollback file, new-image resolution for launcher-owned and legacy
installations, activation refusal, delayed running claim, thread
flush/claim release, a source-order check for flush -> join -> restore ->
return, and the `--help` listing), by the `--stdio` refusal test, by the thread
tests for flush-before-drop and auto-resume, and by real-process relaunch
tests in `crates/siralos-cli/tests/self_rebuild.rs` (arguments, environment,
all three stdio streams, exit status). The same integration file drives the
real `HostBackend` activation through the shared adapter with only the binary
health-check result injected: a real legacy rename-aside swap and a real
launcher journal generation + 1 commit. Every child uses `CREATE_NO_WINDOW` on
Windows and no test spawns a compiler.

The real-binary integration tests in `crates/siralos-cli/tests/launcher.rs`
run temporary entries and use the Cargo-built `siralos-test-helper` helper
image target (always built during the normal workspace build phase; no test
spawns a compiler or linker, and the integration suite is not gated behind an
opt-in feature). They cover launcher argument,
environment, stdio, and exit-code forwarding; current selection, automatic
rollback commit with a path-free stderr notice and clean JSON stdout, spawn-
failure rollback with forwarded arguments/environment/stdin, and path-free
fail-closed refusals; launcher-owned recovery success and health failure; a
real temporary installation where activation commits while the old image
process keeps running, the next launch selects the candidate, and rollback
restores the old digest; `self install` migration, idempotence,
stage installation, running-entry refusal, and collection; killed helper
processes at staged and committed journal points (including the automatic
rollback commit) leaving complete old or new journals; the real built
`siralos` binary running `self install` with the real built launcher binary
and launching through the installed entry; the real built product binary
invoked from an image path running `self activate` and `self rollback`
against the journal, with launches through the installed entry selecting the
committed images; and the Windows running-image collection skip and retry.
Every child is started with `CREATE_NO_WINDOW` on Windows and piped or null
stdio. Tests never write, replace, or delete the repository's own target
binaries; the real-binary tests hardlink or copy them read-only into temporary
roots and remove only their temporary links.
