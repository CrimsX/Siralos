/**
 * Siralos Rust architecture ratchet.
 *
 * Machine-enforced boundaries for the Rust candidate implementation
 * (Stage 3R, ADR 0032). This is a developer guardrail, not a security
 * boundary; the authoritative enforcement for unsafe code is the
 * `unsafe_code = "forbid"` workspace lint.
 *
 * Protects:
 * - canonical identity: the CLI binary is named `siralos`;
 * - workspace shape: exactly crates/siralos-core, crates/siralos-adapters,
 *   crates/siralos-cli — siralos-godot now lives in standalone repo
 *   https://github.com/CrimsX/siralos-godot (no in-repo placeholder);
 * - dependency direction: core depends on nothing; adapters may depend
 *   only on core; cli may depend only on core and adapters;
 * - domain neutrality: `siralos-core` sources contain no Godot-domain
 *   symbols;
 * - unsafe Rust: no `unsafe fn`/`unsafe impl`/`unsafe trait`/`unsafe {`
 *   in any crate source;
 * - dead-code suppressions: no `#[allow(dead_code)]` or
 *   `#![allow(dead_code)]` in any crate source, so dead code cannot hide
 *   behind its own attribute;
 * - edition and formatting policy: edition 2024, rustfmt configuration,
 *   and an explicit rust-toolchain.toml.
 */
import { existsSync, readdirSync, readFileSync, statSync } from "node:fs";
import { join, relative } from "node:path";
import { pathToFileURL } from "node:url";

/** The only crates allowed in the workspace. */
const EXPECTED_CRATES = ["crates/siralos-core", "crates/siralos-adapters", "crates/siralos-cli"];

/** Godot-domain symbols forbidden in `siralos-core` sources. */
export const FORBIDDEN_CORE_SYMBOL_PATTERN =
  /godot|gdscript|\.tscn|\.tres|project\.godot|nodepath|autoload/i;

/**
 * Language-intelligence neutrality (Stage 3R R5): `siralos-core` must
 * stay free of LSP/JSON-RPC transport, process execution, socket
 * infrastructure, async runtimes, and domain-registry concepts. The
 * literal word "LSP" is allowed (position-conversion semantics are
 * documented against the protocol); transport machinery is not.
 */
const FORBIDDEN_CORE_LANGUAGE_PATTERN =
  /json-rpc|content-length|std::process|std::net|tokio|domain registry/i;

/**
 * Generic-structure neutrality (Stage 3R R5): production language
 * modules in `siralos-core` must never encode GDScript/Godot semantic
 * vocabulary in identifiers, fields, or fixtures. Test files may
 * mention the terms as negative assertions, so they are excluded.
 */
const FORBIDDEN_CORE_LANGUAGE_SEMANTIC_PATTERN =
  /extendsType|CharacterBody2D|res:\/\/|class_name|@export|base_type|declared_name|fileAnnotations|parserErrors/i;

/** Dangerous unsafe forms (defense in depth behind the forbid lint). */
const UNSAFE_PATTERN = /\bunsafe\s+(fn|impl|trait|extern|\{)/;

/**
 * ADR 0041: the exact files allowed to contain unsafe Rust.
 *
 * The workspace keeps `unsafe_code = "forbid"`. `siralos-adapters` opts down to
 * `deny` so these audited, Windows-only modules can host the Win32 calls that
 * have no safe wrapper on the pinned toolchain: handle-based directory
 * enumeration and handle-relative rename/link primitives. Everything about the
 * exception is enforced here: the crate, the value, the exact paths, the
 * Windows gate, and a `SAFETY:` note per unsafe block.
 */
const UNSAFE_WAIVER_CRATE = "crates/siralos-adapters";
const UNSAFE_WAIVER_FILES = [
  "crates/siralos-adapters/src/workspace/handle_dir.rs",
  "crates/siralos-adapters/src/workspace/handle_mutation.rs",
];
const UNSAFE_WAIVER_ALLOW_PATTERN = /#!?\[allow\(unsafe_code\)\]/;
const SAFETY_COMMENT_PATTERN = /\/\/\s*SAFETY:/g;
const UNSAFE_BLOCK_PATTERN = /\bunsafe\s*\{/g;
/** Workspace lint tables the waiver crate must restate exactly. */
const WORKSPACE_LINT_TABLES = [
  ["workspace.lints.rust", "rust"],
  ["workspace.lints.rustdoc", "rustdoc"],
  ["workspace.lints.clippy", "clippy"],
];

/**
 * `dead_code` suppressions anywhere under `crates/`.
 *
 * `RUST_STYLE.md` puts the fix before the suppression and forbids suppressing
 * `dead_code` to preserve scaffolding. A dead function behind its own
 * attribute is invisible to every other gate here: the reachability ratchet
 * correctly reports its module as product-reachable, and clippy cannot warn
 * about what the attribute silences. Both functions the 1.0 alignment work
 * removed in round 2 of the consolidation were hiding exactly that way.
 *
 * Every spelling that silences the lint is refused:
 *
 * ```text
 * #[allow(dead_code)]                      attribute
 * #![allow(dead_code)]                     crate-level attribute
 * #[expect(dead_code)]                     expectation; fires only once the item
 *                                          is live, so a dead item still hides
 * #[cfg_attr(<condition>, allow(dead_code))] conditional attribute
 * ```
 *
 * The pattern is anchored on `#[`/`#![` and never crosses a square bracket, so
 * each attribute is judged on its own text: `#[cfg(test)]` and
 * `#[allow(clippy::too_many_lines)]` do not match, and an unrelated comma in a
 * neighbouring attribute cannot bridge into one. Comment tails are not
 * stripped, unlike in the reachability check — a document in a Rust source that
 * spells one of these attributes out is reported too, which is a loud failure
 * an author resolves rather than a silent one.
 */
const DEAD_CODE_ALLOW_PATTERN =
  /#!?\[(?:[^[\]]*,\s*)?(?:allow|expect)\s*\([^)]*\bdead_code\b[^)]*\)/;

/** Allowed workspace dependencies per crate. */
const ALLOWED_DEPENDENCIES = new Map([
  ["siralos-core", new Set()],
  ["siralos-adapters", new Set(["siralos-core"])],
  // siralos-godot is deliberately NOT allowed for siralos-cli: the product
  // workspace must never depend on the external Godot plugin crate, or a bare
  // `git clone` stops building. Only the excluded harness workspace may use it.
  ["siralos-cli", new Set(["siralos-core", "siralos-adapters"])],
]);

/** List Rust source files beneath `directory` (absolute paths). */
export function listRustSources(directory) {
  const files = [];
  const walk = (current) => {
    for (const entry of readdirSync(current)) {
      const full = join(current, entry);
      if (statSync(full).isDirectory()) {
        walk(full);
      } else if (entry.endsWith(".rs")) {
        files.push(full);
      }
    }
  };
  walk(directory);
  return files;
}

/** Extract `name = ...` entries from a TOML `[section]` block. */
function tomlSectionKeys(content, section) {
  const match = content.match(new RegExp(`^\\s*\\[${section}\\]\\s*$`, "m"));
  if (match === null) {
    return [];
  }
  // The header regex may consume leading whitespace (a blank line), so
  // the line ending is searched from the END of the match, never from
  // its start.
  const newline = content.indexOf("\n", match.index + match[0].length);
  if (newline === -1) {
    return [];
  }
  const rest = content.slice(newline + 1);
  const end = rest.search(/^\s*\[/m);
  const block = end === -1 ? rest : rest.slice(0, end);
  return [...block.matchAll(/^\s*([A-Za-z0-9_-]+)\s*=/gm)].map((match) => match[1]);
}

/**
 * Extract `key = value` entries from a TOML `[section]` block.
 *
 * Like [`tomlSectionKeys`], but keeps the literal value so a lint table can be
 * compared exactly.
 */
function tomlSectionEntries(content, section) {
  const match = content.match(new RegExp(`^\\s*\\[${section}\\]\\s*$`, "m"));
  if (match === null) {
    return [];
  }
  const newline = content.indexOf("\n", match.index + match[0].length);
  if (newline === -1) {
    return [];
  }
  const rest = content.slice(newline + 1);
  const end = rest.search(/^\s*\[/m);
  const block = end === -1 ? rest : rest.slice(0, end);
  return [...block.matchAll(/^\s*([A-Za-z0-9_-]+)\s*=\s*(.+)$/gm)].map((match) => [
    match[1],
    match[2].trim(),
  ]);
}

/**
 * ADR 0041 lint-table rule.
 *
 * The workspace must keep `unsafe_code = "forbid"`; the waiver crate must
 * restate every workspace lint with `unsafe_code` lowered to `deny`, add no
 * lint of its own, and drift from no other value. A missing or different root
 * value fails even when the crate table looks right — the exception is only
 * valid under the forbid posture.
 *
 * Pure over the two manifests so the rule can be exercised against fixtures.
 */
export function unsafeWaiverLintErrors(workspaceCargoText, crateCargoText) {
  const errors = [];
  const expected = new Map();
  for (const [section, table] of WORKSPACE_LINT_TABLES) {
    for (const [key, value] of tomlSectionEntries(workspaceCargoText, section)) {
      expected.set(`${table}.${key}`, value);
    }
  }
  const rootRule = expected.get("rust.unsafe_code");
  if (rootRule !== '"forbid"') {
    errors.push(
      `Cargo.toml must keep rust.unsafe_code = "forbid" for the ADR 0041 exception to be valid (found ${rootRule ?? "nothing"})`,
    );
  }
  expected.set("rust.unsafe_code", '"deny"');
  const actual = new Map();
  for (const [section, table] of [
    ["lints.rust", "rust"],
    ["lints.rustdoc", "rustdoc"],
    ["lints.clippy", "clippy"],
  ]) {
    for (const [key, value] of tomlSectionEntries(crateCargoText, section)) {
      actual.set(`${table}.${key}`, value);
    }
  }
  for (const [key, value] of expected) {
    if (actual.get(key) !== value) {
      errors.push(`ADR 0041 lint ${key} must be ${value}, found ${actual.get(key) ?? "nothing"}`);
    }
  }
  for (const key of actual.keys()) {
    if (!expected.has(key)) {
      errors.push(`ADR 0041 lint table must not add ${key}`);
    }
  }
  return errors;
}

/**
 * Workspace crate names referenced by a crate manifest.
 *
 * Covers `[dependencies]`, `[dev-dependencies]`, `[build-dependencies]`,
 * and target-scoped tables such as `[target.'cfg(windows)'.dependencies]`
 * in inline, sub-table, and aliased (`package = "siralos-*"`) forms.
 * Sub-table and target-scoped headers never appear beneath a plain
 * `[dependencies]` header, so the whole file is scanned; none of these
 * spellings may evade the dependency-direction check.
 */
function collectWorkspaceDependencies(content) {
  const names = new Set();
  // Sections whose name ends in "dependencies", including target-scoped
  // tables; collects `name = ...` keys and aliased package pointers.
  for (const match of content.matchAll(/^\s*\[([^\]]*dependencies)\]\s*$/gm)) {
    // The section regex may consume leading whitespace (a blank line),
    // so the line ending is searched from the END of the match, never
    // from its start.
    const newline = content.indexOf("\n", match.index + match[0].length);
    if (newline === -1) {
      continue;
    }
    const rest = content.slice(newline + 1);
    const end = rest.search(/^\s*\[/m);
    const block = end === -1 ? rest : rest.slice(0, end);
    for (const key of block.matchAll(/^\s*([A-Za-z0-9_-]+)\s*=\s*/gm)) {
      names.add(key[1]);
    }
    for (const pkg of block.matchAll(/package\s*=\s*"([^"]+)"/g)) {
      names.add(pkg[1]);
    }
  }
  // Sub-tables such as `[dependencies.siralos-core]`,
  // `[dev-dependencies.x]`, and `[target.'cfg(windows)'.dependencies.x]`,
  // including quoted keys, which are valid TOML.
  for (const match of content.matchAll(
    /^\s*\[[^\]]*dependencies\.(?:"([A-Za-z0-9_-]+)"|([A-Za-z0-9_-]+))\]\s*$/gm,
  )) {
    names.add(match[1] ?? match[2]);
  }
  return [...names];
}

/** Accept either the inline or the table form of the lints opt-in. */
function hasWorkspaceLints(content) {
  if (/^\s*lints\s*=\s*\{\s*workspace\s*=\s*true\s*\}\s*$/m.test(content)) {
    return true;
  }
  return /^\[lints\]\s*$/m.test(content) && /^\s*workspace\s*=\s*true\s*$/m.test(content);
}

/** Read a crate's Cargo.toml as text. */
function readCargoToml(root, crate) {
  return readFileSync(join(root, crate, "Cargo.toml"), "utf8");
}

/** Run every Rust architecture check; returns a list of error strings. */
export function runChecks(root) {
  const errors = [];

  const rootCargo = join(root, "Cargo.toml");
  if (!existsSync(rootCargo)) {
    return [`${rootCargo}: missing workspace Cargo.toml`];
  }
  const rootCargoText = readFileSync(rootCargo, "utf8");

  const members = tomlSectionKeys(rootCargoText, "workspace").filter(
    (key) => key !== "resolver" && key !== "members" && key !== "exclude",
  );
  const memberLines = [...rootCargoText.matchAll(/members\s*=\s*\[([^\]]*)\]/g)].flatMap((match) =>
    [...match[1].matchAll(/"([^"]+)"/g)].map((entry) => entry[1]),
  );
  // The nightly-only fuzz crate must stay outside the stable workspace
  // (docs/development/SUPPLY_CHAIN.md toolchain policy).
  const excludeLines = [...rootCargoText.matchAll(/exclude\s*=\s*\[([^\]]*)\]/g)].flatMap((match) =>
    [...match[1].matchAll(/"([^"]+)"/g)].map((entry) => entry[1]),
  );
  if (!excludeLines.includes("fuzz")) {
    errors.push("Cargo.toml: the nightly-only fuzz crate must be excluded from the workspace");
  }

  // The differential harness is a separate, excluded workspace. It is the one
  // component allowed to depend on the external Godot plugin, so it must stay
  // out of the product workspace — and because it is outside, this check is
  // the only place its manifest and sources are inspected at all.
  if (!excludeLines.includes("harness")) {
    errors.push("Cargo.toml: the differential harness must be excluded from the workspace");
  }
  const harnessCargo = join(root, "harness", "Cargo.toml");
  if (!existsSync(harnessCargo)) {
    errors.push("harness/Cargo.toml: missing excluded harness workspace");
  } else {
    const harnessText = readFileSync(harnessCargo, "utf8");
    if (!/^\[workspace\]\s*$/m.test(harnessText)) {
      errors.push("harness: the harness must declare its own [workspace]");
    }
    if (!/^\s*publish\s*=\s*false\s*$/m.test(harnessText)) {
      errors.push("harness: private crates must set publish = false");
    }
    if (!/unsafe_code\s*=\s*"forbid"/.test(harnessText)) {
      errors.push("harness: the product lint policy must be restated (unsafe_code = forbid)");
    }
    if (!/missing_docs\s*=\s*"deny"/.test(harnessText)) {
      errors.push("harness: the product lint policy must be restated (missing_docs = deny)");
    }
    const allowedHarnessDependencies = new Set([
      "siralos-core",
      "siralos-adapters",
      "siralos-cli",
      "serde",
      "serde_json",
      "sha2",
      "toml",
      "ratatui",
      "time",
      "criterion",
      "proptest",
    ]);
    for (const dependency of collectWorkspaceDependencies(harnessText)) {
      if (!allowedHarnessDependencies.has(dependency)) {
        errors.push(`harness: unexpected dependency ${dependency}`);
      }
    }
    // The unsafe backstop cannot see the harness from the product workspace.
    for (const file of listRustSources(join(root, "harness", "src"))) {
      if (UNSAFE_PATTERN.test(readFileSync(file, "utf8"))) {
        errors.push(`${relative(root, file)}: forbidden unsafe form`);
      }
    }
  }
  if (memberLines.length === 0) {
    errors.push("Cargo.toml: workspace members must be declared explicitly");
  }
  for (const member of EXPECTED_CRATES) {
    if (!memberLines.includes(member)) {
      errors.push(`Cargo.toml: workspace member ${member} is missing`);
    }
  }
  for (const member of memberLines) {
    if (!EXPECTED_CRATES.includes(member)) {
      errors.push(`Cargo.toml: unexpected workspace member ${member} (no placeholder domains)`);
    }
  }
  if (members.length > 0) {
    errors.push(`Cargo.toml: unexpected keys in [workspace] table: ${members.join(", ")}`);
  }
  if (!/^\s*resolver\s*=\s*"3"\s*$/m.test(rootCargoText)) {
    errors.push('Cargo.toml: workspace resolver must be "3"');
  }
  if (!/^\s*edition\s*=\s*"2024"\s*$/m.test(rootCargoText)) {
    errors.push('Cargo.toml: workspace edition must be "2024"');
  }

  // Exactly the three crates exist, with no placeholder domains.
  const cratesDirectory = join(root, "crates");
  if (!existsSync(cratesDirectory)) {
    return [`${cratesDirectory}: missing crates directory`];
  }
  const present = readdirSync(cratesDirectory).filter((entry) =>
    existsSync(join(cratesDirectory, entry, "Cargo.toml")),
  );
  for (const crate of present) {
    if (!EXPECTED_CRATES.includes(`crates/${crate}`)) {
      errors.push(`crates/${crate}: unexpected crate (no placeholder or hypothetical domains)`);
    }
  }
  for (const crate of EXPECTED_CRATES) {
    if (!present.includes(crate.slice("crates/".length))) {
      errors.push(`${crate}: missing crate`);
    }
  }

  for (const crate of EXPECTED_CRATES) {
    const cargoText = readCargoToml(root, crate);
    if (!/^name\s*=\s*"([^"]+)"\s*$/m.test(cargoText)) {
      errors.push(`${crate}: Cargo.toml must declare a name`);
    }
    if (!/^\s*edition\.workspace\s*=\s*true\s*$/m.test(cargoText)) {
      errors.push(`${crate}: edition must come from the workspace (edition 2024)`);
    }
    if (crate === UNSAFE_WAIVER_CRATE) {
      // ADR 0041: Cargo cannot mix `lints.workspace = true` with an override,
      // so the waiver crate restates the workspace lint table by hand with
      // `unsafe_code` lowered to `deny`.
      if (hasWorkspaceLints(cargoText)) {
        errors.push(
          `${crate}: the ADR 0041 waiver crate must restate the workspace lints, not inherit them`,
        );
      }
      const workspaceText = readFileSync(join(root, "Cargo.toml"), "utf8");
      for (const message of unsafeWaiverLintErrors(workspaceText, cargoText)) {
        errors.push(`${crate}: ${message}`);
      }
    } else if (!hasWorkspaceLints(cargoText)) {
      errors.push(`${crate}: workspace lints must be enabled`);
    }
    for (const [, value] of cargoText.matchAll(
      /^\s*(?:rust\.)?unsafe_code\s*=\s*"([^"]+)"\s*$/gm,
    )) {
      if (crate !== UNSAFE_WAIVER_CRATE || value !== "deny") {
        errors.push(
          `${crate}: only ${UNSAFE_WAIVER_CRATE} may set unsafe_code, and only to "deny" (ADR 0041); found "${value}"`,
        );
      }
    }
    if (!/^\s*publish\s*=\s*false\s*$/m.test(cargoText)) {
      errors.push(`${crate}: private crates must set publish = false`);
    }
    const dependencies = collectWorkspaceDependencies(cargoText).filter((key) =>
      key.startsWith("siralos-"),
    );
    const crateName = crate.slice("crates/".length);
    const allowed = ALLOWED_DEPENDENCIES.get(crateName) ?? new Set();
    for (const dependency of dependencies) {
      if (!allowed.has(dependency)) {
        errors.push(
          `${crate}: forbidden workspace dependency on ${dependency} (direction: ${[...allowed].join(", ") || "none"})`,
        );
      }
    }
    if (crate === "siralos-core" && dependencies.length > 0) {
      errors.push("siralos-core: the domain-neutral core must have no workspace dependencies");
    }
    // The hashing crate is a harness-only dependency. The product hashes through
    // `siralos_core::identity`, so a product manifest that reaches for `sha2`
    // directly would create a second digest source — the same class of duplicate
    // authority the one-owner rules forbid elsewhere.
    if (collectWorkspaceDependencies(cargoText).includes("sha2")) {
      errors.push(
        `${crate}: the product workspace must not depend on sha2 directly; hash through siralos_core::identity (only harness/Cargo.toml may use it)`,
      );
    }
  }

  // The CLI binary identity.
  const cliCargo = readCargoToml(root, "crates/siralos-cli");
  const binNames = [...cliCargo.matchAll(/\[\[bin\]\][\s\S]*?name\s*=\s*"([^"]+)"/g)].map(
    (match) => match[1],
  );
  if (!binNames.includes("siralos")) {
    errors.push('crates/siralos-cli: the binary must be named "siralos"');
  }

  // Toolchain and formatting policy are explicit and deterministic.
  if (!existsSync(join(root, "rust-toolchain.toml"))) {
    errors.push("rust-toolchain.toml: an explicit toolchain is required");
  } else {
    const toolchain = readFileSync(join(root, "rust-toolchain.toml"), "utf8");
    if (!/^\s*channel\s*=\s*"[^"]+"\s*$/m.test(toolchain)) {
      errors.push("rust-toolchain.toml: a channel must be pinned");
    }
  }
  if (!existsSync(join(root, "rustfmt.toml"))) {
    errors.push("rustfmt.toml: deterministic formatting configuration is required");
  } else {
    const rustfmt = readFileSync(join(root, "rustfmt.toml"), "utf8");
    if (!/^\s*max_width\s*=\s*79\s*$/m.test(rustfmt)) {
      errors.push("rustfmt.toml: max_width must be 79");
    }
  }

  // Domain neutrality of core, plus the unsafe backstop, over all sources.
  for (const crate of EXPECTED_CRATES) {
    for (const source of listRustSources(join(root, crate))) {
      const content = readFileSync(source, "utf8");
      // R10 — determinism/ownership.rs references Godot paths as
      // architecture navigation metadata (decision 14); it contains no
      // domain semantics.
      // R10c — runtime/readiness.rs and runtime/doctor.rs mirror the
      // oracle's readiness vocabulary verbatim ("Godot executable
      // present", ids like `godot_executable`, DoctorCapabilities
      // fields): external capability-input names, not domain semantics
      // (decision 16). The exemption covers ONLY those two files;
      // every other src/runtime source still fails.
      // R13 — security.rs, doctor.rs, and instructions.rs mirror the
      // oracle's authority/introspection vocabulary verbatim (`godot.*`
      // capability ids, catalogue `/godot*` command ids, doctor areas):
      // external input names frozen for byte parity, not domain semantics
      // (decisions 22-23). Exemption covers ONLY those three files;
      // the frozen command vocabulary itself moved to the harness
      // (`harness/src/replay_commands.rs`, Phase 1), so no core file earns
      // that exemption any more.
      // R13.3 — reference.rs and research.rs join them: the only Godot
      // mentions are the shared digest-primitive path
      // (`crate::godot::digest`, the historical layout both
      // implementations share) and the frozen oracle source-kind name
      // (`ResearchSourceKind::GodotDocs` / "godot-docs"), an external
      // input name required for byte parity (decision 24). Neither file
      // carries domain semantics.
      const runtimeExempt =
        source.includes(join("src", "runtime", "readiness.rs")) ||
        source.includes(join("src", "runtime", "doctor.rs"));
      // R13.4 - executor/context.rs, executor/scope.rs, planning/mod.rs
      // and planning/policy.rs join them: the only Godot mentions are the
      // capability-area label ("godot"), the default source-context
      // exclusion prefix (".godot/"), and the frozen oracle marker
      // vocabulary (containsGodotSceneOrResourceReference), all external
      // input/output names required for byte parity (decision 26). None
      // of these files carries domain semantics.
      const r13AuthorityExempt =
        source.includes(join("src", "security.rs")) ||
        source.includes(join("src", "doctor.rs")) ||
        source.includes(join("src", "instructions.rs")) ||
        source.includes(join("src", "reference.rs")) ||
        source.includes(join("src", "research.rs")) ||
        source.includes(join("src", "executor", "context.rs")) ||
        source.includes(join("src", "executor", "scope.rs")) ||
        source.includes(join("src", "planning", "mod.rs")) ||
        source.includes(join("src", "planning", "policy.rs"));
      const coreOutsideGodot =
        crate === "crates/siralos-core" &&
        !source.includes(join("src", "determinism")) &&
        !runtimeExempt &&
        !r13AuthorityExempt;
      if (coreOutsideGodot && FORBIDDEN_CORE_SYMBOL_PATTERN.test(content)) {
        errors.push(`${source}: siralos-core must stay domain-neutral (Godot symbol present)`);
      }
      if (crate === "crates/siralos-core" && FORBIDDEN_CORE_LANGUAGE_PATTERN.test(content)) {
        errors.push(
          `${source}: siralos-core must stay language-intelligence-neutral (LSP transport, process, socket, async runtime, or domain-registry symbol present)`,
        );
      }
      const sourceName = source.split(/[\\/]/).pop();
      const languageProduction =
        crate === "crates/siralos-core" &&
        source.includes(join("src", "language")) &&
        sourceName !== "tests.rs" &&
        sourceName !== "property_tests.rs";
      if (languageProduction && FORBIDDEN_CORE_LANGUAGE_SEMANTIC_PATTERN.test(content)) {
        errors.push(
          `${source}: siralos-core language modules must stay GDScript-semantic-neutral (GDScript/Godot vocabulary present)`,
        );
      }
      const waiverSource = relative(root, source).split(/[\\/]/).join("/");
      const isUnsafeWaiver = UNSAFE_WAIVER_FILES.includes(waiverSource);
      if (UNSAFE_PATTERN.test(content) && !isUnsafeWaiver) {
        errors.push(`${source}: unsafe Rust is forbidden in the Siralos foundation`);
      }
      // ADR 0041: the waiver is two exact files, Windows-only, with a SAFETY
      // note per unsafe block. A third file carrying the attribute, a waiver
      // outside Windows, or an unannotated unsafe block all fail here.
      if (UNSAFE_WAIVER_ALLOW_PATTERN.test(content) && !isUnsafeWaiver) {
        errors.push(
          `${source}: only ${UNSAFE_WAIVER_FILES.join(" or ")} may allow unsafe_code (ADR 0041)`,
        );
      }
      if (isUnsafeWaiver) {
        if (!UNSAFE_WAIVER_ALLOW_PATTERN.test(content)) {
          errors.push(`${source}: the ADR 0041 waiver file must declare #[allow(unsafe_code)]`);
        }
        if (!/#!?\[cfg\(windows\)\]/.test(content)) {
          errors.push(`${source}: the ADR 0041 waiver file must be gated to Windows`);
        }
        const unsafeBlocks = (content.match(UNSAFE_BLOCK_PATTERN) ?? []).length;
        const safetyNotes = (content.match(SAFETY_COMMENT_PATTERN) ?? []).length;
        if (unsafeBlocks === 0) {
          errors.push(
            `${source}: the ADR 0041 waiver file declares the allowance but contains no unsafe block`,
          );
        }
        if (safetyNotes < unsafeBlocks) {
          errors.push(
            `${source}: every unsafe block in the ADR 0041 waiver file needs a // SAFETY: note (${safetyNotes} notes for ${unsafeBlocks} blocks)`,
          );
        }
      }
      if (DEAD_CODE_ALLOW_PATTERN.test(content)) {
        errors.push(
          `${source}: dead_code must not be suppressed; remove the dead code or delete the attribute (RUST_STYLE.md: fixes come before suppressions, and dead_code must not be suppressed to preserve scaffolding)`,
        );
      }
    }
  }

  return errors;
}

function main() {
  const root = join(import.meta.dirname, "..");
  const errors = runChecks(root);
  if (errors.length > 0) {
    console.error("Rust architecture violations:");
    for (const error of errors) {
      console.error(`  - ${error}`);
    }
    process.exit(1);
  }
  console.log("Rust architecture check passed.");
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  main();
}
