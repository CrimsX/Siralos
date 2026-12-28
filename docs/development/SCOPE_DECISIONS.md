# Scope decisions

Status: owner-approved target for the `refactor` branch. This file records the
owner decisions that supersede the recommendations in `SCOPE_AUDIT.md`. The
history is in git; delete or archive both working documents with the old docs.

## Cross-cutting target

- One bounded turn loop: send -> stream/collect -> append assistant -> run tools sequentially -> append results -> repeat. Default 8 rounds, hard 32.
- One approval hook, one cancellation token, seven frontend events: TextDelta, ReasoningDelta, ToolStarted, ToolFinished, ApprovalRequested, Usage, TurnFinished.
- Keep one-time exact approval binding, post-approval recheck, and a simple append-only path-free approval audit.
- Approvals: manual | auto. Permissions: default | full-access. Manual is the default.
- Default permissions start with the whole workspace readable and writable; the user may narrow the whitelist. Full access is host-wide, has no whitelist, and allows editing Siralos control files.
- Bash is available in every permission mode and is never confined by the file whitelist. Manual prompts for it; Auto runs it unless a hook asks or denies.
- Whitelist is a positive allowed-read/allowed-write set over workspace-relative file/folder entries. Writes are a subset of reads. No per-path allow/ask/deny hierarchy.
- Show approvals under the text input; Shift+Tab toggles manual/auto. `/permissions` changes permission mode and whitelist. Runtime changes are session-only.
- PreToolUse hooks are a small configured list of executable argv commands returning allow | ask | deny. Ask forces manual review even in Auto; noninteractive ask denies. No payload rewriting. Trusted config only.
- One paper trail: `/cost` is token-only; `/context` and footer show ~used/working-max tokens and percentage; no pricing.
- Threads persist only provider-visible conversation history after a settled TUI turn; no authority restoration.
- `/rebuild` revalidates config/guidance/skills/plugins, runs Cargo when in a Siralos source checkout, then hands the terminal to the newly built binary. No receipts, health probes, staging, recovery, or rollback state.
- Plugins: trusted out-of-process JSON-RPC tools/services host. Standalone module folders; RSS Rust SDK crate builds an executable. `~/.siralos/modules` auto-loads; `<cwd>/modules` requires user enablement. Extension phases: tools -> prompt/context/hooks -> services -> providers -> UI -> apps/thing kinds. No Wasm runtime/build/lock/recovery platform.

## Feature decisions

| ID | Decision |
| --- | --- |
| F01 | Keep simplified core loop with the owner additions above: threads load/save seam, approval binding/recheck, audit log. Remove SiralosApplication/ResponseMachine/Phase, ToolRoundRunner and generic approval/projection plumbing. |
| F02 | Keep deterministic fake + one OpenAI-compatible client + small Anthropic Messages mapper. Keep model listing: `/models`, `/model [id]` (session-only). Remove generic/provider duplicate stacks, Responses, replay/record, strict collector, model catalog/gate, rich provider events. Keep redaction. |
| F03 | Keep `read`, `list`, `search` (simple names), safe resolver/containment/limits. Simplify results; drop read modes/hash/revision UI. Remove legacy workspace.read, revision registry, Windows handle/scoped variants, unavailable mutation/Git surfaces. |
| F04 | Simplify write/edit: write creates new file, edit replaces one literal occurrence; preimage backup, exact preview, approval/recheck, same-directory atomic replace. Remove scoped_edit, outside_read, hardlink/quarantine state machines. Full access allows editing control files. |
| F05 | One permission-only command runner; exact plan binding + recheck + audit; bounds. Remove sandbox abstractions/probes, node/npm runner remnants, legacy direct path, duplicate supervisors. |
| F06 | Manual/Auto x default/full-access model; whitelist; PreToolUse hooks; exact one-use approval; one audit writer/format. Remove capability-policy engine, per-path ask/deny, shared approval ledger, big picker/modal frameworks. |
| F07 | Small durable self-contained undo entry per change; `/undo` pops newest when exact after-digest matches; new-file undo removes unchanged file; old checkpoint dirs untouched. |
| F08 | Keep transcript/input/status/stream/TUI; no mouse. Static prefix popup; guided line-by-line `/provider setup`; no forms/pickers/panels; compact status. F21 mouse removed. |
| F09 | Remove interactive `--stdio`; keep TUI + headless `--print`. |
| F10 | Headless uses same loop/tools/modes; no stdin approval prompts (manual-needed calls deny); final-only text or one minimal JSON record; no eval/worker/replay plumbing; prompt verbatim (no /skill). |
| F11 | Plain positive whitelist commands + flags; replace per-file Edit grants; remove Windows picker. Startup flags and `/permissions read|write <path>`, `/permissions default|full-access`, `/permissions reset-whitelist`. `/permissions approvals` replaced by Shift+Tab. |
| F12 | Workspace declaration: one strict small `siralos.toml`; keep `[context]` while context controls remain; skills selection and module declarations removed. No build tables or migration messages; invalid file fails startup or `/rebuild` (all-or-nothing). |
| F13 | Trusted user config only `provider` and `hooks`; strict invalid = failure, missing = unconfigured; writes atomic. Remove godot/quality/references/moduleApproval/replay fields and diagnostics layers. |
| F14 | Commands: help, context, tools, cost, modules, models, model, provider, provider setup, provider clear, permissions, undo, new, clear, rebuild, exit, plus each active skill name as command. Remove /skill, /evolve, /mouse, /ui-*, /reload, /self-rebuild, undo ids. Slash only at column 0, idle-only. `/clear` clears current saved thread after confirmation; `/new` starts new thread. |
| F15 | Provider/model forms replaced by `/provider setup` and `/model`; no separate reload. |
| F16 | Built-in guidance + optional `~/.siralos/prompt.md` + workspace-root `AGENTS.md` only. Bounded, fail loudly; ordering built-in -> personal -> project -> skill. |
| F17 | Refactor/improve current context engine (budget, pressure, pair-preserving trim, evidence sanitization) after benchmark; remove duplicate snapshot/fingerprint/cache/tool-visibility overhead. Keep projection hook. Improve estimator and working-max configurability. |
| F18 | `/tools` plain active registry with categories; no permission status/projection debug. |
| F19 | Skills are folders: global `~/.siralos/skills/<name>/SKILL.md`, local `<cwd>/.agents/skills/<name>/SKILL.md`; local overrides. No `skills` selection in siralos.toml. Folder name = command. All loaded at startup/rebuild; no includes/resources/scripts; invalid fails rebuild. |
| F20 | One session token ledger: provider-reported input/output/cached exact ints, cached subset, no fabricated zeros, no currency. `/cost` exact, footer compact; totals survive /new,/clear; reset only process. |
| F21 | Remove mouse support entirely; keyboard scrolling and terminal-native selection. |
| F22 | Trusted out-of-process JSON-RPC plugin host, folder modules, Rust SDK crate/executable; global auto-load, local explicitly enabled; phased extension points (tools -> prompt/context/hooks -> services -> providers -> UI -> apps/thing kinds). No Wasm platform. |
| F23 | Remove `siralos.lock`, build identity/lock verification and `siralos lock`; ignore old locks. |
| F24 | Remove in-harness build pipeline/vendoring/artifact verification; no compiler invocation except `/rebuild`'s explicit source-build handoff. |
| F25 | Remove recovery suite, known-good state, ledgers, attempt/detach/child machinery; legacy state untouched. |
| F26 | Remove self-build/self-failure records; `/rebuild` fold-in build+restart is the replacement. |
| F27 | Remove managed launcher, self install/activate/rollback, content-addressed images and journals. |
| F28 | `/self-rebuild` removed; superseded by `/rebuild`. |
| F29 | Keep simplified durable threads: provider-visible history only; simple format, active pointer, `/new`, `/clear`, retention. No claims/quarantine/fingerprints; last-writer-wins; warnings non-blocking; every TUI session. |
| F30 | Remove Windows desktop app and all UI/layout/dependencies. |
| F31 | Remove declarative UI panel host and `/ui-*`; future plugin UI is a new API. |
| F32 | Remove evaluation suite from product (evaluation.rs, harness evaluate, task datasets/reports). |
| F33 | Remove evolution workflow and `/evolve` entirely; corpus structs temporarily moved into evaluation during incremental removal. |
| F34 | Remove research subsystem, gate and evidence. |
| F35 | Remove external references and aliases. |
| F36 | Remove language intelligence and rust_outline tool/example from core; optional plugin later. |
| F37 | Remove doctor/readiness report apparatus; keep security redaction + terminal sanitizer. |
| F38 | Remove record/replay provider (settled by F02). |
| F39 | Keep only live command-plan, digest/canonicalization, context dependencies and result types; remove unused determinism/runtime/identity manifests. |
| F40 | Remove Godot config residue (settled by F13). |
| V01 | Focused tests only; delete parity/snapshot test sprawl; safety tests stay. |
| V02 | Remove differential harness, oracle corpus and gate scripts; history stays in git, port selected invariants to unit tests. |
| V03 | Trim scripts to fmt/clippy/test plus optional link/secret check; remove custom gates/proofs/Node lint setup. |
| V04 | One ordinary Linux/Windows Rust CI workflow; remove assurance/evidence/CodeQL/release workflows. |
| V05 | Archive docs in git; replace with short README, DESIGN, SECURITY, DEVELOPMENT. |
| V06 | Remove fuzz, experiments, benches, old examples/proofs; at most one minimal plugin example later. |
| V07 | Remove reachability catalogue/checker. |

## Remaining implementation notes

- This list is the scope record, not an implementation log. Keep `SCOPE_AUDIT.md` until the cut is complete.
- The context benchmark recommendation chose refactor/improve; any future trimming should preserve budget/pressure/trimming/sanitization behavior.
- Work is on branch `refactor`; never push without owner approval.

## Implementation progress

Completed on `refactor` (most recent last):

- 65f9305 refactor: remove the Windows desktop frontend
- fb970d2 refactor: remove the dormant research subsystem
- 15096ca refactor: remove mouse support
- 079c1b8 refactor: remove doctor and readiness reporting
- e7323e2 refactor: remove the /evolve command surface
- c473bff refactor: remove the evolution workflow core
- d70745e docs: record the approved scope decisions
- 4ffa7d4 refactor: stop exposing the UI panel commands
- 6577fa0 refactor: remove the UI command enum and dispatch arms
- f45a8ad refactor: remove V06 fuzz, experiment and benchmark artifacts
- 0cada72 ci: replace the assurance matrix with ordinary Rust CI
- fc5d074 docs: remove the reachability catalogue and gate
- 2709b7a chore: trim obsolete quality gates and proof scripts
- f6bb711 refactor: remove the differential harness and corpus
- 74e3b86 refactor: remove the rust_outline proof fixtures
- e1b8eab refactor: remove orphaned rust_outline test helpers
- 6afcd97 refactor: remove the language-intelligence core
- 007f199 refactor: retire the /self-rebuild command surface
- a1140c6 refactor: remove self-rebuild and relaunch machinery
- aa994c1 refactor: retire self build and self failure commands
- a6ed150 refactor: clear self build and failure CLI remnants
- 5f229c6 docs: log completed scope-refactor slices
- c1c7941 refactor: retire the /reload command
- 3ba3a46 refactor: retire the /provider remove command
- c0862ef refactor: delete retired provider-remove stdio helper
- c5aebac test: drop stale provider-remove helper tests
- 13a90b4 docs: refresh refactor progress log
- 05889bd refactor: remove the external-reference subsystem modules
- 28b0124 refactor: remove Godot config residue
- 7d9468b refactor: remove the quality config section
- 4afbf4e refactor: remove the references config section
- 835bb47 refactor: retire legacy lock, recovery, and self CLI commands
- b01b6ba refactor: remove recovery and self-update libraries
- 03df172 refactor: remove lock, build identity, and rust_outline
- c9b2c40 refactor: remove module build declarations
- 404803a refactor: remove the evaluation suite
- 1aeaef9 docs: refresh refactor progress log
- 44057c2 refactor: prune unused core modules
- 58a7c2c refactor: remove replay configuration and session wiring
- 1bfc4b8 refactor: remove the recorded replay provider
- 35312a6 refactor: remove provider recording and core replay types
- 4852656 refactor: remove replay flush seam
- 0b795a2 refactor: remove the UI panel host
- 1c90818 refactor: simplify the /tools registry output
- 206608c refactor: remove the interactive --stdio entry
- be7e74b refactor: remove the outside-read subsystem
- 50ea0e2 refactor: remove scoped edit and handle mutation machinery
- 2472173 refactor: remove the Windows permissions picker and scoped tools
- 5573bc1 refactor: retire legacy skill invocation
- 80631ac refactor: remove the strict bounded-turn collector
- 92e52c9 refactor: remove the OpenAI Responses protocol
- 423cefc refactor: collapse the provider HTTP stacks
- c6c8db0 refactor: remove the model listing gate
- 72d5efc refactor: add guided provider setup and clear commands
- d8273dc refactor: remove legacy provider and model form UI
- c603786 refactor: simplify the read, list, and search tools
- 07c38f2 refactor: make /model switches session-only
- 33465ea refactor: remove legacy skill selection and catalog
- ecf86cc refactor: collapse command execution to one permission-only runner
- 8ba8bc5 refactor: remove unused configuration diagnostics and writers
- c07c190 refactor: simplify undo command to restore latest
- f367ce9 test: make Windows timeout markers deterministic
- da5b66b refactor: remove legacy workspace models and read modes
- 2db180a refactor: add /help and workspace AGENTS.md guidance
- 4a1c172 refactor: remove conversation thread claim locking
- 2e2731e refactor: simplify thread saves to last-writer-wins
- cbc2885 refactor: remove conversation thread fingerprints
- bf39428 refactor: add confirmed /clear command
- cbe3b25 refactor: collapse named providers onto shared adapter
- 7d2af23 refactor: fail startup on invalid workspace documents
- a473cd1 refactor: replace checkpoints with small undo entries
- da26520 refactor: remove disposable evidence projection cache
- 995661d refactor: load folder skills as slash commands
- 105eb34 refactor: remove workspace module declarations
- 2830a7a refactor: remove unused instruction and URI helpers
- d66acd4 refactor: remove the Wasm module platform
- 589e1a7 docs: remove stale user config schema
- 2e73b00 refactor: remove unused per-path read policy
- ee7899f refactor: remove dead projection revision field
- 9d1ad1b refactor: collapse provider wrappers onto shared client
- 8d8b0cb refactor: add manual and auto approval modes
- 20f205b refactor: add configured PreToolUse hooks
- 3a0e100 refactor: add workspace whitelist permissions
- a05bfb4 refactor: add startup session flags

The scope is not yet fully implemented; the decisions above remain the target.
