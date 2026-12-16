# Self update: activation and rollback

Status: describes the `siralos self activate` and `siralos self rollback`
commands and the installation discipline they use. The implementation lives in
`crates/siralos-adapters/src/self_activate/mod.rs`, with the file and process
seam in `crates/siralos-adapters/src/self_activate/effects.rs` and the bounded
record in `crates/siralos-adapters/src/self_activate/record.rs`.

## Commands

```text
siralos self activate [--stage <dir>] [--installation <path>]
siralos self rollback [--installation <path>]
```

`self activate` takes one successful `self build` stage. `--stage` names the
stage explicitly; without it, activation uses the most recently modified
successful stage directory directly under `<state>/self/`. `--installation`
names another installed executable; without it, both commands use the running
executable. The two flags are distinct: `--stage` selects the candidate stage,
`--installation` selects the target executable, and `rollback` accepts only
`--installation`.

## Activation order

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

## Rollback order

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

The swap therefore never renames over a file and never deletes the running
image: it stages the candidate beside the installation, moves the installed
image aside to a rollback name tied to the run, and renames the staged
candidate into the absent path. The same rename-aside discipline restores a
previous image and performs a rollback. Every move refuses an existing
destination atomically: on Windows the seam calls the audited
`NtSetInformationFile` rename with replacement disabled on retained source and
parent-directory handles; on Unix it publishes an exclusive hard link, which
fails when the destination exists, and then unlinks the source. A process
killed inside that Unix two-step move can leave both names, each holding the
complete bytes, and a failed source unlink likewise leaves both complete names
and refuses the move. The module has no cleanup delete path for a binary image,
so no rollback, failed, or older image is removed by activation or rollback; on
Unix the source unlink is part of the move primitive.

## Installation record

The record is a bounded JSON document (at most 4096 bytes) under
`<state>/self/installation-<installation-key>.json`, never beside the
executable, which may be read-only. One record exists per installation: the key
is the SHA-256 of the canonical installation path (the parent directory is
canonicalized and the platform path bytes are hashed), so two installations
with the same file name do not share or overwrite state. It is written
atomically before the first rename and updated after the health check. Its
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
`rollback_pending`, `rolled_back`, and `rollback_reverted`. The record reader
bounds the bytes and validates the schema, kind, status, run ids, digests,
installation key, version, and single-component file names; it refuses a
malformed record or a record whose key differs from the lookup key rather than
interpreting it.

## Crash window

There is no journal beyond the installation record. A process killed between
the two renames, or after the second rename but before the installed health
check and record update, leaves the `pending` record and the images where the
kill left them. The next invocation does not recover that state automatically
and no automatic-recovery claim is made. The record lets an operator inspect
what was in flight, and `self rollback` can restore a recorded rollback image
explicitly when it is still present. A kill during rollback is likewise left
as `rollback_pending` for inspection.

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

## Cleanup

Cleanup of older rollback images is chosen not to happen at all. The module has
no cleanup delete path for a binary image (the Unix move's source unlink is part
of the move primitive): older rollback images, failed images, and a staged
candidate left by a failed activation remain under their unique run-tied names
for inspection. No later activation removes them, and the running image is
never deleted while it runs on Windows.

## Typed refusals

Activation uses `SELF_ACTIVATE_STAGE_INVALID`, `SELF_ACTIVATE_STAGE_NOT_FOUND`,
`SELF_ACTIVATE_RECEIPT_INVALID`, `SELF_ACTIVATE_CANDIDATE_INVALID`,
`SELF_ACTIVATE_DIGEST_MISMATCH`, `SELF_ACTIVATE_HEALTH_FAILED`,
`SELF_ACTIVATE_VERSION_MISMATCH`, `SELF_ACTIVATE_INSTALLATION_INVALID`,
`SELF_ACTIVATE_STATE_INVALID`, `SELF_ACTIVATE_STATE_FAILED`,
`SELF_ACTIVATE_STAGE_FAILED`, `SELF_ACTIVATE_ROLLBACK_EXISTS`,
`SELF_ACTIVATE_SWAP_FAILED`, `SELF_ACTIVATE_INSTALLED_HEALTH_FAILED`,
`SELF_ACTIVATE_INSTALLED_DIGEST_MISMATCH`, `SELF_ACTIVATE_RESTORE_FAILED`, and
`SELF_ACTIVATE_RECORD_FAILED`. Rollback uses `SELF_ROLLBACK_MISSING`,
`SELF_ROLLBACK_STATE_INVALID`, `SELF_ROLLBACK_TARGET_MISMATCH`,
`SELF_ROLLBACK_IMAGE_INVALID`, `SELF_ROLLBACK_DIGEST_MISMATCH`,
`SELF_ROLLBACK_INSTALLATION_INVALID`, `SELF_ROLLBACK_STATE_FAILED`,
`SELF_ROLLBACK_SWAP_FAILED`, `SELF_ROLLBACK_RESTORE_FAILED`,
`SELF_ROLLBACK_HEALTH_FAILED`, and `SELF_ROLLBACK_RECORD_FAILED`.

## Tests

Hermetic tests in `crates/siralos-adapters/src/self_activate/tests.rs` inject
an in-memory file and process seam for the success path, candidate health
failure, installed health failure with restore, failed restore, staging, state
and swap write/rename failures, record update failures on both success and
failure paths, rollback success, rollback health failure with revert, missing
and mismatched rollback images, another installation with the same file name,
crash-window rollback with an absent installation, retained older rollback
images, collision and malformed-record refusals, and the latest-stage default
through the injected seam. A real filesystem test uses the host file seam on a
temporary directory and verifies installed bytes equal the candidate and the
rollback image equals the previous bytes. A real process test compiles a tiny
siralos-protocol helper with the toolchain in the temp directory, activates
over copies, and exercises the real health process and rollback. A Windows-only
real test runs a copy, confirms rename-over is refused, activates while that
copy is running, and confirms the renamed-aside running image cannot be
deleted. No test touches the repository's own target binary.
