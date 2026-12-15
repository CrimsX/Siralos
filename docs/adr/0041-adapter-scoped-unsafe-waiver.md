---
id: ADR-0041
status: accepted
domains: [architecture, security]
paths:
  - Cargo.toml
  - ROADMAP.md
  - crates/siralos-adapters/Cargo.toml
  - crates/siralos-adapters/src/lib.rs
  - crates/siralos-adapters/src/workspace/handle_dir.rs
  - crates/siralos-adapters/src/workspace/handle_mutation.rs
  - crates/siralos-adapters/src/workspace/mod.rs
  - crates/siralos-adapters/src/tool/workspace_tools.rs
  - scripts/check-rust-architecture.mjs
supersedes: []
---

# ADR 0041 — Adapter-Scoped Unsafe Waiver for Handle-Based Directory Enumeration

- Status: accepted (owner-directed, 2026-11-15)
- Date: 2026-11-15
- Related: ADR 0036 (lean product model), ADR 0038 (default mutable execution
  tools), `docs/development/RUST_STYLE.md` §Unsafe Rust

## Context

Phase 2a is proving that a workspace operation can be bound to an object the
Host authorized, rather than to a name that is re-resolved later. The
handle-bound exact read proved that for one file: it walks from a directory
handle, opens each component relative to the handle before it, and reads the
bytes from the handle it verified. Listing is the next consumer, and it cannot
be built on the pinned primitives.

`cap_std::fs::Dir::entries()` reaches
`cap_primitives::fs::read_base_dir`, and on Windows that path calls
`concatenate(start, path)` and then `std::fs::read_dir(full_path)` — a
reconstructed pathname (`cap-primitives-4.0.2/src/windows/fs/
read_dir_inner.rs:21-30`). The same code is in 4.0.3, so moving the lock does
not change it. The other locked candidates do not help: `winx 0.36.4` exposes
handle-to-path queries only, `winapi-util 0.1.11` exposes handle-based file
information but no enumeration, and `walkdir 2.5.0` is path-based.

The only API that enumerates a directory from an existing handle is
`GetFileInformationByHandleEx` with a directory information class. It is
reachable through `windows-sys`, which declares it as an `unsafe extern fn`.
The workspace sets `unsafe_code = "forbid"` for every crate, and `forbid`
cannot be allowed locally, so no safe wrapper can be composed from what is
pinned today.

## Decision

The workspace keeps `unsafe_code = "forbid"`. One crate, `siralos-adapters`,
opts down to `deny` through an explicit lint table that restates every workspace
lint (Cargo cannot mix `lints.workspace = true` with an override, so the table is
written out):

```toml
[lints.rust]
missing_docs = "deny"
unsafe_code = "deny"

[lints.rustdoc]
broken_intra_doc_links = "deny"

[lints.clippy]
dbg_macro = "deny"
todo = "deny"
```

Exactly two files may then carry `#[allow(unsafe_code)]`:
`crates/siralos-adapters/src/workspace/handle_dir.rs`, Windows-only, which
exposes a **safe, private** surface that enumerates a directory from an
already-authorized `cap_std::fs::Dir`; and
`crates/siralos-adapters/src/workspace/handle_mutation.rs`, Windows-only, which
exposes a **safe, private** surface for handle-relative rename-to-quarantine
and exclusive hard-link install/restore over retained file and directory
handles. Everything above them — the walk, the gates, the projection, and the
caller's authority checks — stays safe code.

The architecture check is extended with a stricter rule rather than a
relaxation: it keeps requiring workspace-lint inheritance from every crate,
then permits these overrides only in `siralos-adapters`, only with the value
`deny`, and only two `allow(unsafe_code)` files, at those exact paths, gated to
Windows, with a `SAFETY:` comment on every `unsafe` block. Any other crate that
overrides `unsafe_code`, or any third waiver file, fails the check.

### The wrapper's contract

- **Safe entry point.** `entries(&cap_std::fs::Dir)` returns an owned iterator
  over entry names. Callers never see a handle, a pointer, or a length.
- **No pathnames.** The handle comes from the caller's `Dir`
  (`try_clone()` → `into_std_file()` → `as_raw_handle()`); nothing is
  reconstructed, reopened, or re-checked by name.
- **Cursor ownership.** Windows resumes enumeration per handle, so the first
  call of each scan uses `FileIdBothDirectoryRestartInfo` and later calls use
  `FileIdBothDirectoryInfo`. The observed guarantee is **sequential restart on
  one held handle**: two scans of the same open handle both begin at the first
  entry, because each scan restarts rather than inheriting position.
- **Bounded, aligned buffer.** The buffer is 8-byte aligned and bounded; it
  grows only on `ERROR_MORE_DATA`, up to a ceiling, after which the call fails
  with a typed error instead of growing without limit. The retry path is
  covered by a Windows test that forces a small initial buffer, so the retry
  earns its place rather than being assumed.
- **Struct marshalling.** `FILE_ID_BOTH_DIR_INFO` records are walked with the
  documented `NextEntryOffset` chain, names are read through the declared
  `FileNameLength`, and `.`/`..` and any malformed record are rejected rather
  than trusted.

### RUST_STYLE protocol

- Isolation: one file, one crate, one API.
- Documentation: a `SAFETY:` comment on every `unsafe` block, naming the
  handle validity, the buffer alignment, and the length contract.
- Testing: Windows tests for restart semantics, repeated scans, the
  `ERROR_MORE_DATA` retry, bounded-buffer refusal, and the policy-filtered
  listing proof.
- Fuzzing and benchmarking are recorded as not applicable to this call: the
  input is kernel-supplied and walked against declared lengths, and the
  operation is a single Win32 query with no measurable hot path. If either
  becomes applicable, the protocol applies.

## Consequences

- Scoped listing becomes provable on Windows without a pathname route, and the
  same primitive is what recursive search will need.
- The workspace keeps a single forbid posture; the exceptions are two audited
  files, enforced mechanically by the architecture check.
- The proof begins fixture-only; the later scoped production route is recorded
  in the amendment below.
- If a vetted crate later accepts an existing directory handle and supports the
  pinned toolchain, the waiver should be revisited and preferably removed.
  If the exception is declined instead, scoped listing and search stay
  unavailable and Phase 2a stays open without them.

## Amendment 2026-11-17: scoped production route

The handle-bound read, listing, and search adapters are now Windows production
code for the one-run `siralos --permissions` session. The waiver is unchanged:
the same file carries the same Windows gate and `SAFETY:` notes, and at that
time the architecture check enforced exactly one exception. Ordinary launches
keep the name-based routes; no new unsafe surface is added.

## Amendment 2026-11-26: audited native mutation primitive

The owner approved one additional Windows-only audited adapter file,
`crates/siralos-adapters/src/workspace/handle_mutation.rs`, for the tested
native rename and no-clobber hard-link operations. It exposes private safe
functions over `NtSetInformationFile` for ordinary `FileRenameInformation`
(move to quarantine) and ordinary `FileLinkInformation` (class 11, exclusive
install or restore), both with replacement disabled. The caller supplies the
retained source and authorized parent directory handles plus one validated
relative leaf; raw handles and the variable-length records stay internal.

The existing pinned `windows-sys` version gains only the
`Wdk_Storage_FileSystem` and `Win32_System_IO` features needed by those
declarations. There is no bypass-access-check class, no other information
class, no unrelated call surface, no new dependency version, and no workspace
lint relaxation. The module is declared for Windows tests only until a scoped
caller is integrated; the production scoped Edit route remains unavailable
pending real Host path-grant, exact-approval, checkpoint, and recovery
verification. The architecture check permits exactly `handle_dir.rs` and
`handle_mutation.rs`, both Windows-only, with the existing crate lint limit,
exact path checks, and a `SAFETY:` note per unsafe block.

## Amendment 2026-12-14: scoped edit temporary-name disposition

The owner approved exactly one additional ordinary `NtSetInformationFile`
information class for the same Windows-only audited file,
`crates/siralos-adapters/src/workspace/handle_mutation.rs`:
`FileDispositionInformation` (class 13). It is exposed as one private safe
operation that takes one retained file handle and marks the object behind it
for deletion when that handle closes. It accepts no pathname, no parent
handle, no leaf, no other handle, and no other file.

The operation is allowed for exactly the two temporary names the Host itself
creates and holds for one scoped edit, and for no other purpose: the held
staged replacement handle, so its temporary sibling name disappears when the
handle closes; and the held quarantined original handle, so its temporary
sibling name disappears when the handle closes, and only after the published
edit has been verified against the staged object and the approved after
digest and the checkpoint has been marked Applied.

It forbids path-based deletion (no `DeleteFile`, `RemoveFile`, or pathname
unlink is added); disposition on any handle other than those two Host-held
temporary handles, on a user file or a name that merely matches a
temporary-name pattern, on the published target, or on any verification
handle; and disposition of the quarantined original while it is the only
recoverable copy of a failed install. A failure before publish never marks
the quarantined original and leaves it recoverable with the checkpoint not
Applied. A cleanup failure after a verified, applied edit is reported as a
typed, path-free outcome that says the edit landed and the temporary names
remain; it never rolls the published edit back.

The existing two operations and their behaviour are unchanged. No other
information class, bypass-access-check class, unrelated call surface, new
dependency version, or lint relaxation is added; the pinned `windows-sys`
already carries these declarations in the existing `Wdk_Storage_FileSystem`
feature. The module is now a production Windows module because the
unregistered scoped edit install path calls it; no CLI, composition, or
`EditTool` route is registered, so the product scoped Edit route remains
unavailable.
