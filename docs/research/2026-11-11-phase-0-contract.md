# Siralos Phase 0 product contract and baseline

The first deliverable is a standard coding harness that works with zero
plugins. A user can open a folder, control its file access, inspect model
context, and select optional plugins built from locked inputs. This contract
records the decisions needed to start the
[overhaul plan](2026-11-04-overhaul-phases.md#L160). Milestone status lives in
[ROADMAP.md](../../ROADMAP.md#L492).

## Standard harness

- One Host session owns provider requests, conversation state, tool dispatch,
  approvals, cancellation, and request inspection. Keep the existing three
  Rust crates and their dependency direction.
- The standard bundle offers bounded list, search, and exact read, plus write
  and edit behind scope, action approval, revision, and checkpoint checks.
  User-confirmed undo restores eligible Host-tool changes. Commands appear as
  executable only where the backend proves the advertised restrictions.
- Project instructions, Skill guidance, workspace content, and conversation
  history have distinct provenance. The Host projects bounded context and loads
  selected Skill bodies on demand. Persistent learned memory needs a separate
  product decision.
- Use the existing Module ecosystem for executable plugins. A versioned package
  describes its source, build inputs, recipe, checks, exports, and requested
  capabilities. Its lock binds resolved input and output identities. A
  composition lock also identifies the exact Host/base, adapters, selected
  guidance, and resolved settings. The user grants authority separately.
  Selection and acquisition are explicit operations.

[Lean product and extension model](../adr/0036-lean-product-composition-and-extension-model.md),
[declarative module application](../adr/0040-declarative-module-application.md),
[default tools and execution contract](../adr/0038-default-mutable-execution-tools.md).

## First plugin and build target

Select a **Rust source outline** as the first reference plugin. When reviewing a
large Rust file such as the session composition source, the agent can ask for a
bounded list of its top-level declarations and then read the portions it needs.
The plugin accepts one workspace file handle, requests the file through the Host,
and returns names and declaration kinds. Include source locations when the parser
can report them reliably. The first export requests only workspace Read.

Use a real parser dependency such as `syn` so the example exercises a transitive
dependency chain. Bound input, output, and guest execution. The live coding-loop
proof must show a useful outline for an allowed file, a refusal for a denied
file, and a useful error for invalid Rust. This reference package proves the
general tool contribution path against Siralos source. The external Godot module
has its own compatibility check before any public interface retirement.

Choose a **Linux x86-64 builder** and a **`wasm32-wasip2` component artifact** for
the first build proof. The repository already uses that component target for
conformance fixtures. Use Cargo's dependency resolution, pin the toolchain and
Linux build environment, and provide the resolved crate sources as read-only
inputs to an isolated build. Resolution can fetch the approved locked inputs
explicitly. The build and checks run offline with declared inputs and a bounded
output directory. Phase 2b proves execution restrictions on this target before
Siralos offers the build operation.

Start from the existing Wasm component runtime. Version the tool contribution
interface, verify component identity before loading, and grant the guest only
the Host imports it needs. Phase 3 builds the example twice in independent
environments, varies ambient inputs, and checks the artifact digests and denial
of undeclared inputs before making a reproducibility claim.

[Component conformance builder](../../scripts/domain/build-conformance-guests.mjs),
[current module interface](../../crates/siralos-adapters/wit/module-abi.wit),
[component host decision](../adr/0034-godot-domain-host-boundary.md).

## Permissions and first explorer

Use the existing terminal UI for the first explorer on Windows. The opened
folder is the canonical workspace. The user sees the initial rules before
starting a run. Ordinary workspace files inherit Read from the root and Edit
starts off. The user can change either rule. A more specific explicit user
rule overrides inherited rules and protected Host denials take precedence.
Edit requires Read and preserves per-action confirmation for Host writes.
Listing, search, and model context obey the same effective Read scope.

An explicitly blocked item returns a denial. A known outside-file read or edit
request pauses for a popup that shows the exact target, operation, and once or
session scope. The original workspace root stays canonical. The Host binds
the grant to the operation and resource identity. Providers receive relative
names or opaque aliases. Changes to the grant invalidate stale requests.

On revocation, the Host stops new operations under that grant, fences results
from in-flight work, closes affected handles, and cancels and reaps affected
child processes before reporting effective revocation. Subsequent projections
remove affected source material, including raw tool results and summaries.
Already transmitted bytes and committed effects are outside that cutover.

Commands and builds use declared scopes before launch. The execution backend
must enforce those scopes, including network restrictions and child cleanup.
An unanticipated denied child access returns a refusal. The first popup flow
handles direct Host requests. Host checkpoint and undo guarantees apply to
Host file mutations.

| Platform       | Current command path from source                                      | Phase 0 delivery choice                                                                                        |
| -------------- | --------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------- |
| Windows x86-64 | The current backend refuses process execution.                        | First explorer and Host file permissions. Native controlled builds require Windows-specific Phase 2b evidence. |
| Linux x86-64   | Pinned SRT runs where the host-read restrictions and live probe pass. | First controlled build proof and plugin reference target. Per-file command scopes require new evidence.        |
| macOS          | Pinned SRT runs where the host-read restrictions and live probe pass. | Exercise the shared file policy and validate command scopes before claiming support.                           |

The first build target and terminal UI are implementation choices for this
plan. The platform matrix describes source behavior and target scope.

[Permission and explorer requirements](2026-11-04-overhaul-phases.md#L249),
the current execution backend (which was
`crates/siralos-adapters/src/process/permission_backend.rs`'s predecessor under
`crates/siralos-adapters/src/process/` when this plan was written;
**deleted 2026-11-28** by ADR 0043 slice (c), so the path no longer resolves — the
permission-only backend under `crates/siralos-adapters/src/process/permission_backend.rs` is what
runs approved commands now).

## Fixed baseline workload

Record the source commit, lock digests, toolchain and target, build profile,
fixture bytes, and executable digest with every measurement. Use the same
build profile and workload for comparisons.

| Exercise                    | Fixed input and observation                                                                                                                                                                                                                                                                                                                                                  |
| --------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Startup                     | Launch `siralos --cwd <fixture> --print "phase 0 baseline" --json` with an explicit deterministic fake profile. Run one warm-up and seven timed samples. Record median process-to-completed-JSON time and verify the answer.                                                                                                                                                 |
| Coding effects              | Use the pinned differential cases `default-tools.edit-replaces`, `undo.restore-ok`, `default-tools.write-refuses-protected`, and `default-tools.bash-unavailable`. Observe byte changes, undo, protected-path refusal, and the refusal adapter. A live platform execution claim needs separate evidence.                                                                     |
| Projected context           | Send `phase 0 baseline`, `/context`, and `/exit` to `siralos --stdio` with the fixture as its working directory. Compare stable bytes with and without a selected Skill. The file `.siralos/skills/baseline.md` contains UTF-8 `Read the named file before proposing edits.` followed by LF.                                                                                 |
| Request size and read round | Put `needle in hay` in `note.txt` without a trailing newline. An approved local OpenAI-compatible fixture answers `Read note.txt and return its exact text.` with a `read` call followed by the observed file text. Count the actual JSON request-body bytes for both rounds and both Skill settings. This includes system guidance, messages, and tool schemas.             |
| Repeated sessions           | Run the existing evaluation command with 1 and 16 labelled targets for the same scratch workspace and deterministic fake provider. For each target count, run one warm-up and seven measured processes. Sample private bytes at a requested 2 ms interval and report the median of sampled peaks and the completed run counts. The comparison table accepts at most 16 runs. |

Use separate scratch workspace and user-state directories for the workload.
On Windows pass the scratch `USERPROFILE` to the child process. The fake
profile selects provider `deterministic-fake`, model `echo`, and profile name
`baseline`. For the selected-Skill variant add `skills = ["baseline"]`.

The loopback profile selects provider `phase0-loopback`, model `echo`,
protocol `openai-completions`, and a server bound only to `127.0.0.1` with
endpoint path `/v1`. It uses a fixture-only environment credential. Run
`siralos --profile-digest <fixture>` for each variant and write the result as
`profileApproval` in the scratch user state's `.siralos/config.json`. The fixture sends
OpenAI streaming responses. The tool call ID is `phase0-read`, and its input
sets `path` to `note.txt` and `mode` to `exact`. Compare wire measurements
with runs using the same protocol and fixture.

[Startup smoke invocation](../../scripts/release-smoke-test.mjs#L111),
[edit fixture](../../tests/differential/corpus/default-tools.edit-replaces.json),
[undo fixture](../../tests/differential/corpus/undo.restore-ok.json),
[protected-write fixture](../../tests/differential/corpus/default-tools.write-refuses-protected.json),
[refusal adapter fixture](../../tests/differential/corpus/default-tools.bash-unavailable.json),
[Skill loader](../../crates/siralos-adapters/src/skills_loader.rs#L145),
[projection byte display](../../crates/siralos-cli/src/output.rs#L16),
[evaluation entry point](../../harness/src/bin/siralos-harness.rs#L121),
[comparison limit](../../crates/siralos-core/src/evaluation.rs#L22).

## Observed baseline and verification

Local source identity `07ee812`. Measured
with Rust 1.97.1 on `x86_64-pc-windows-msvc`, the dev profile, Node 26.1.0,
and npm 11.13.0. The fresh executable reported `siralos 0.0.0`.

Executable SHA-256
`0a94730e10d471425bfc5e5fee227d9e7187a6112c950a3be9d9e6840304a05a`.

| Lockfile             | SHA-256                                                            |
| -------------------- | ------------------------------------------------------------------ |
| `Cargo.lock`         | `8af2aeab49b362637b8e62ec9f95efc5762cda871adcccdd2a28f34ad275ca88` |
| `harness/Cargo.lock` | `eb626840db2a2ed63afa7ec44b9f709e2085b7faf206498faf2083ac7bf8dca5` |

The repository treats root `.reasonix/` as local client metadata. The root-only
rule in [.prettierignore](../../.prettierignore) excludes it from formatting.
`git ls-files -- .reasonix` returned no tracked paths. A metadata sample changed
from `ignored: false` to `ignored: true` under `prettier --file-info`. The
overhaul plan and a nested sample remained eligible for formatting.

The initial offline resolution lacked `reqwest` and `ratatui`. After
`cargo fetch --locked` for each workspace, the active GNU toolchain failed
because `gcc.exe` was unavailable. The installed Visual Studio 2022 x64
compiler and MSVC Rust toolchain reached the linker, which needed Windows SDK
libraries. The successful build supplied headers and x64 libraries from the
two pinned 10.0.26100.1 NuGet packages via the developer shell's `INCLUDE`
and `LIB`. The packages were extracted to temporary storage for this run. The Visual Studio developer shell reported 17.14.38. SDK headers came from `c/Include/10.0.26100.0` and the libraries from `c/um/x64` and `c/ucrt/x64`.

[Microsoft SDK headers](https://www.nuget.org/packages/Microsoft.Windows.SDK.CPP/10.0.26100.1),
[Microsoft SDK x64 libraries](https://www.nuget.org/packages/Microsoft.Windows.SDK.CPP.x64/10.0.26100.1).

| Measurement              | Observed                                                                                                                                                                              |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Fake-provider startup    | **14.66 ms median** from seven measured launches following one warm-up. Samples in ms: 15.35, 14.66, 14.38, 14.47, 14.72, 15.23, 14.41. Each answer matched the fixed prompt.         |
| Stable projected context | **1,576 B** without the Skill and **1,781 B** with it. The 44 B Skill file adds **205 B** including projected markers and identity.                                                   |
| Loopback request bytes   | **6,140 B → 6,575 B** without the Skill, **6,373 B → 6,808 B** with it. Both runs completed one real `read` tool round and returned the expected file text.                           |
| Repeated sessions        | **1,781,760 B** median sampled peak private memory for one session (3 turns) and **2,596,864 B** for 16 sessions (48 turns). All measured processes returned the expected run counts. |

| Criterion                        | Check and observation                                                                                                                                                                 | Status |
| -------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------ |
| Formatting checks project files  | `npm run check` originally stopped on 116 local metadata files. After the scoped ignore, format and lint passed.                                                                      | pass   |
| Static repository checks         | The gate passed docs, docs truth, project context, identity, public hygiene, secret hygiene, Rust architecture, and the reachability ratchet before the first Rust build obstruction. | pass   |
| Product executable builds        | `cargo build --offline --locked --bin siralos` exited 0 in the MSVC developer shell with the temporary SDK.                                                                           | pass   |
| Startup, context, and read round | Fresh `--print`, `--stdio`, and loopback fixtures returned the measurements and expected answers above.                                                                               | pass   |
| Differential behavior            | `npm run check:differential` exited 0 with 351/351 required cases, four explicit platform skips, and one accepted informational deviation.                                            | pass   |
| Repeated-session memory          | Fresh `siralos-harness evaluate` runs with 1 and 16 targets produced the expected reports and the sampled medians above.                                                              | pass   |
| Full repository gate             | The Windows `npm run check` log reached the last test target with both Clippy runs successful, 1,759 Rust tests passed, and 2 ignored. It recorded the differential result above.     | pass   |

The final gate used the MSVC developer shell with the temporary SDK and a
process-local `PATH` limited to the build tools and Windows system directories.
Two credential tests read `PATH` as a fixture and refused the earlier shell's
value because it exceeded their 4,096-byte limit. Both passed with the
shorter value. The verification log SHA-256 is
`5dde395d47baae2cdacb917cf96025f166d33001935c38fe795485448553e8be`.

Linux build containment and Windows command support require their Phase 2b
checks. Release identity and licensing decisions remain in the roadmap.

The evaluation corpus digest was
`a8231395c95c154126faf6b16495e6e61dd7e0a16a60563b97514881dad12b13`.
The harness executable SHA-256 was
`3ffd3f3ca88e99c7d745baf8ea9002927b9678e121cdd662c81d84a63035d656`.
At the requested 2 ms interval, the one-session processes yielded two or
three observations and the 16-session processes yielded nine or ten. These
are sampled peaks and describe this fixed debug workload.

The independent review caught the 16-run comparison limit and clarified
that the pinned command-refusal case exercises the refusal adapter. The
revised workload uses those constraints, scratch user state, and measured
request bodies that include system guidance. The reviewer rechecked the
contract and scoped formatting rule.
