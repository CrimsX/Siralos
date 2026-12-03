# Reachability catalogue

Status: a **ratchet**, not a proof. This document lists the product modules the
product cannot reach, so that unreachable code stays catalogued instead of
accumulating silently. `npm run check:reachability` fails when a module is
unreferenced by every product crate but absent from the list below, when a listed
module has become referenced again, or when the list's stamp no longer matches the
corpus manifest digest. The stamp at the end of this page is that digest rather
than a version number: milestone status, versions included, belongs to the
canonical status file, and the documentation-truth gate enforces it.

**What the check actually does** — a module counts as referenced when a line
outside its own file or directory reaches into it (`commands::`,
`crate::commands`) or imports it (`use … commands;`). A bare mention — a field
named after it or a comment (comment tails are stripped) — is not a reference: a
module the product never imports is unreachable however often its name appears in
prose.

**What counts as a product module** — the catalogue covers product modules only. A
file declared under a `#[cfg(test)]` attribute is test code, not a product module:
`#[cfg(test)] mod tests;` compiles only under `cargo test`, so the file it names is
the suite. The check reads that attribute from the file's declaration site — the
sibling `mod.rs`, the parent file, or the crate root — and never from the file name,
so a genuinely unreferenced non-test module called `tests` cannot hide behind the
exclusion. A declaration it cannot locate leaves the module in the set: failing to
recognise a test-only module over-lists, which is the direction this check tolerates.

Five limits, stated so they cannot become hiding places. String literals are not
parsed, so a literal containing `identifier::` still counts as a reference — the
one residual way a genuinely unimported module could stay unlisted, which is why a
listed module is spot-checked by a human before anything is deleted. It is
**textual and import-shaped**: a module reached only through a glob import or a
macro expansion is reported unreachable when it is not, which over-lists. It is
**module-level**: it says nothing about individual items inside a reachable module.
And reachability here is **direct**: a module imported only by another unreachable module is not
listed, so this catalogue is a lower bound on the unreachable set, not an exact
enumeration. The module set and the reference scan agree on test-only module
_files_ — the same predicate decides both, so a test-only file is not a production
referencer, and a module only a test suite imports is catalogued rather than counted
as reached. Neither direction strips `#[cfg(test)]` regions that sit inside a
product file, so a reference from an inline test module still counts: that can still
hide a module imported only from an inline test region, while a module imported only
from a test-only file is now catalogued — over-listing, the direction this check
tolerates.
What it does guarantee is the direction that matters — a product module nothing
imports must be listed, so unreachable product code cannot arrive unlisted — and
it never proves that a listed module is genuinely dead.

**Why a listed module stays.** Usually because a pinned differential subject
replays it: deleting it would delete coverage, not just lines. The removal is then
a deliberate corpus amendment with its own review, never a cleanup side effect.

**External-facing artifacts are not reachability entries.** Some files are read by
users and tooling rather than by Rust code, so no product reference will ever
exist for them — for example `schemas/user-config.schema.json`, the declared
external contract of `siralos.toml` (draft 2020-12 `$id`, recorded in
[PROTOCOL_VERSIONING.md](PROTOCOL_VERSIONING.md), kept with the fixtures per
decision 40 Q4). They are catalogued here by name for completeness and are not
governed by the reference rule.

<!-- reachability:begin -->

stamp: corpus manifest sha256:1558531a210dac261aa39e033dc01a17439992a443f62662ab6e6d00727262e7

| Module                                                     | Corpus subjects that mention it                                                                                                                                                                                                 | Sole consumer            |
| ---------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------ |
| `crates/siralos-adapters/src/language/uri.rs`              | `content-identity-contract-digest`, `language-definition`, `language-diagnostics`, `security-permissions`                                                                                                                       | harness (`harness/src/`) |
| `crates/siralos-adapters/src/module/host.rs`               | `composition-lock`, `composition-lock-build`, `composition-lock-verify`, `composition-skill-consumption`, `composition-skills`, `default-tools`, `evolve-proposal`, `icm.phase-contract`, `task-contract`, `ui-components`      | harness (`harness/src/`) |
| `crates/siralos-adapters/src/process/command_runners.rs`   | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-adapters/src/process/runtime_execution.rs` | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-adapters/src/provider/generic.rs`          | `context-projection`, `provider-generic`, `tui-render`                                                                                                                                                                          | harness (`harness/src/`) |
| `crates/siralos-adapters/src/provider/openai.rs`           | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-adapters/src/provider/sse.rs`              | `icm.phase-contract`, `task-contract`, `tui-render`                                                                                                                                                                             | harness (`harness/src/`) |
| `crates/siralos-adapters/src/provider/tool_names.rs`       | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-adapters/src/recovery/launch.rs`           | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-adapters/src/research.rs`                  | `research-policy`                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-adapters/src/self_build/seam.rs`           | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-adapters/src/tool/bash_tool.rs`            | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-adapters/src/tool/mutation_tools.rs`       | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-adapters/src/tool/scoped_edit.rs`          | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-adapters/src/tool/workspace_tools.rs`      | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-cli/src/headless.rs`                       | `runtime-readiness.doctor`                                                                                                                                                                                                      | harness (`harness/src/`) |
| `crates/siralos-cli/src/interactive/undo.rs`               | `checkpoint`, `undo`                                                                                                                                                                                                            | harness (`harness/src/`) |
| `crates/siralos-cli/src/recovery_attempt.rs`               | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-cli/src/self_build.rs`                     | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/context/controls.rs`              | `context-controls`, `language-diagnostics`                                                                                                                                                                                      | harness (`harness/src/`) |
| `crates/siralos-core/src/determinism/decisions.rs`         | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/determinism/discovery.rs`         | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/determinism/environment.rs`       | `determinism-replay`                                                                                                                                                                                                            | harness (`harness/src/`) |
| `crates/siralos-core/src/determinism/helpers.rs`           | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/determinism/ownership.rs`         | `cli-session`                                                                                                                                                                                                                   | harness (`harness/src/`) |
| `crates/siralos-core/src/determinism/ports.rs`             | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/determinism/reproducibility.rs`   | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/identity/artifact.rs`             | `content-identity-artifact-digest`, `icm.dependency-manifests`, `icm.phase-contract`, `runtime-execution`, `runtime-readiness.budgets`, `runtime-readiness.doctor`                                                              | harness (`harness/src/`) |
| `crates/siralos-core/src/identity/canonical.rs`            | `executor-brief`                                                                                                                                                                                                                | harness (`harness/src/`) |
| `crates/siralos-core/src/identity/manifests.rs`            | `content-identity-manifests`, `executor-brief`, `icm.dependency-manifests`                                                                                                                                                      | harness (`harness/src/`) |
| `crates/siralos-core/src/identity/sha256.rs`               | `checkpoint`, `language-diagnostics`, `language-structure`, `undo`, `workspace-revision`                                                                                                                                        | harness (`harness/src/`) |
| `crates/siralos-core/src/identity/staleness.rs`            | `icm.dependency-manifests`, `planning-runtime`                                                                                                                                                                                  | harness (`harness/src/`) |
| `crates/siralos-core/src/instructions.rs`                  | `instructions-resolution`                                                                                                                                                                                                       | harness (`harness/src/`) |
| `crates/siralos-core/src/language/definition.rs`           | `language-definition`                                                                                                                                                                                                           | harness (`harness/src/`) |
| `crates/siralos-core/src/language/diagnostic.rs`           | `language-diagnostics`, `runtime-readiness.doctor`                                                                                                                                                                              | harness (`harness/src/`) |
| `crates/siralos-core/src/language/position.rs`             | `composition-context-control`, `composition-lock`, `composition-lock-build`, `composition-lock-verify`, `composition-skill-consumption`, `composition-skills`, `task-contract`                                                  | harness (`harness/src/`) |
| `crates/siralos-core/src/language/structure.rs`            | `language-structure`, `recovery-taxonomy`                                                                                                                                                                                       | harness (`harness/src/`) |
| `crates/siralos-core/src/language/symbol.rs`               | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/language/truncate.rs`             | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/language/validation.rs`           | `content-identity-contract-digest`, `determinism-replay`, `executor-brief`, `icm.dependency-manifests`, `icm.phase-contract`, `planning-runtime`, `recovery-taxonomy`, `reference-identity`, `research-policy`, `task-contract` | harness (`harness/src/`) |
| `crates/siralos-core/src/projection/cache.rs`              | `tui-render`                                                                                                                                                                                                                    | harness (`harness/src/`) |
| `crates/siralos-core/src/projection/calibration.rs`        | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/projection/estimator.rs`          | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/projection/trim.rs`               | `context-projection`, `language-diagnostics`                                                                                                                                                                                    | harness (`harness/src/`) |
| `crates/siralos-core/src/provider/turn.rs`                 | `cli-session`, `provider-turn`                                                                                                                                                                                                  | harness (`harness/src/`) |
| `crates/siralos-core/src/runtime/artifacts.rs`             | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/runtime/faults.rs`                | `runtime-readiness.budgets`, `user-config`                                                                                                                                                                                      | harness (`harness/src/`) |
| `crates/siralos-core/src/runtime/readiness.rs`             | `runtime-readiness.budgets`, `runtime-readiness.doctor`, `runtime-readiness.identity`, `runtime-readiness.lifecycle`                                                                                                            | harness (`harness/src/`) |
| `crates/siralos-core/src/runtime/supervision.rs`           | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/security.rs`                      | `content-identity-contract-digest`, `security-permissions`                                                                                                                                                                      | harness (`harness/src/`) |
| `crates/siralos-core/src/tool/display_input.rs`            | —                                                                                                                                                                                                                               | harness (`harness/src/`) |
| `crates/siralos-core/src/tool/events.rs`                   | `provider-turn`, `tool-loop`, `tui-render`                                                                                                                                                                                      | harness (`harness/src/`) |
| `crates/siralos-core/src/tool/round.rs`                    | `tool-loop`                                                                                                                                                                                                                     | harness (`harness/src/`) |
| `crates/siralos-core/src/ui/spec.rs`                       | `checkpoint`, `context-projection`, `domain-capability`, `domain-lifecycle`, `git-inspection`, `tui-render`, `ui-components`                                                                                                    | harness (`harness/src/`) |
| `crates/siralos-core/src/workspace/effect.rs`              | —                                                                                                                                                                                                                               | harness (`harness/src/`) |

<!-- reachability:end -->
