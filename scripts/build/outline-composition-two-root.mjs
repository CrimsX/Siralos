/**
 * Two-root composition reconstruction for the reference rust-source-outline
 * component (delivery item 4, slice C).
 *
 * This is an opt-in developer proof (`npm run proof:outline-composition`), not
 * part of `npm run check`, and it never writes inside the repository: every
 * build tree, composition root, isolated home and scratch file lives under one
 * system-temp stage directory created here.
 *
 * The proof reconstructs the SAME composition twice, in two independent roots,
 * and compares the advisory locks a real `siralos lock` run writes:
 *
 *   1. consume the two-root build proof (run
 *      `scripts/build/outline-two-root.mjs`, or reuse its summary when
 *      `--summary <path>` is supplied) and obtain the artifact path, size and
 *      SHA-256 for each root;
 *   2. stage an independent composition per root: the built artifact at
 *      `plugins/rust-outline/rust-outline.component.wasm`, a
 *      `module-manifest.toml` naming the package identity, the workspace
 *      `siralos.toml` declaring only that module plus its
 *      `[modules.rust-outline.build]` block, and an isolated `USERPROFILE`
 *      home whose `.siralos/config.json` carries the exact module approval the
 *      loader requires. The build declaration is written to `siralos.toml`
 *      because that is the document the product reads it from
 *      (`load_module_declarations` -> `module_build_fields`); the module folder
 *      manifest carries the package identity the declaration resolves against;
 *   3. run the built `target/debug/siralos.exe` with cwd = the root and
 *      `USERPROFILE` = the isolated home, command `siralos lock`;
 *   4. compare the two `siralos.lock` files byte-for-byte and check each one
 *      internally: schemaVersion 4, no `profileDigest` key (and no
 *      `layoutDigest`, which a fresh isolated home cannot declare),
 *      `modules[0].digest` == `builds[0].output.digest` == the artifact digest,
 *      the measured recipe/toolchain/target/ordered inputs, and a re-run that
 *      re-derives the identical lock. The product exposes no non-interactive
 *      "lock is current" verb (`siralos lock` always re-derives and rewrites,
 *      and the only current/stale renderer is the scoped `/modules` view), so
 *      currency is evidenced as an idempotent rewrite and is named that way,
 *      never reported as a product status this proof did not observe;
 *   5. negative control: flip one declared input byte in root B, re-run, expect
 *      a typed `BUILD_INPUT_DRIFT` refusal and root B's lock byte-unchanged,
 *      then revert the byte and prove the lock is re-derived identically.
 *
 * Every check fails closed, naming the expected and observed values wherever it
 * compares two values, prints one PASS line per assertion, and the process
 * exits non-zero on any mismatch. The report lists both lock digests, the
 * artifact digest and the comparison.
 *
 * The product only writes a lock on Windows, so this proof refuses to run
 * elsewhere instead of reporting a green result it did not observe.
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  closeSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  readdirSync,
  rmSync,
  statSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, isAbsolute, join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPOSITORY = join(HERE, "..", "..");
const EXAMPLE = join(REPOSITORY, "examples", "rust-source-outline");
const BUILD_PROOF = join(HERE, "outline-two-root.mjs");
const SIRALOS = join(REPOSITORY, "target", "debug", "siralos.exe");
const ARTIFACT_NAME = "siralos_rust_source_outline.wasm";
const TARGET = "wasm32-wasip2";
const MODULE_ID = "rust-outline";
const MODULE_PATH = "plugins/rust-outline";
const COMPONENT_NAME = "rust-outline.component.wasm";
const OUTPUT_PATH = "plugins/rust-outline/rust-outline.component.wasm";
const MODULE_ABI = "siralos:rust-source-outline@0.1.0";
const RECIPE = "cargo-vendored/1";
const LOCK_SCHEMA_VERSION = 4;
const LOCK_RENDERER = "tui";
const LOCK_FILE_NAME = "siralos.lock";
const LOCK_ADVISORY_LINE = "siralos.lock written (advisory)";
const HEX_SHA256 = /^[0-9a-f]{64}$/;
const CASES = ["case-a", "case-b"];
/**
 * The artifact the package records for this recipe (ROADMAP section 11 item 4,
 * and the same expectation `outline-two-root.mjs` asserts). Pinned here too so
 * a supplied `--summary` cannot substitute different bytes that merely agree
 * with its own recorded-expectation field; both constants move together when
 * the recorded artifact legitimately changes.
 */
const RECORDED_ARTIFACT = {
  bytes: 888410,
  sha256: "bb0e9c62aac8b57816bdcf2a398084b0de79966a657e556ffb8ae74bb78db1a7",
};

/** Root-level lock keys this reader knows about. */
const LOCK_ROOT_KEYS = new Set([
  "guidanceDigest",
  "hostVersion",
  "layoutDigest",
  "lockDigest",
  "profileDigest",
  "renderer",
  "schemaVersion",
]);
const LOCK_BUILD_KEYS = new Set(["moduleId", "recipe", "target", "toolchain"]);
const LOCK_INPUT_KEYS = new Set(["digest", "path"]);
const LOCK_OUTPUT_KEYS = new Set(["digest", "path"]);
const LOCK_MODULE_KEYS = new Set(["digest", "id", "path"]);

function messageOf(error) {
  return error instanceof Error ? error.message : String(error);
}

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function requireString(value, label) {
  if (typeof value !== "string" || value.length === 0) {
    throw new Error(`${label} must be a non-empty string`);
  }
  return value;
}

function requireDigest(value, label) {
  if (typeof value !== "string" || !HEX_SHA256.test(value)) {
    throw new Error(`${label} must be 64 lowercase hex characters`);
  }
  return value;
}

function expectEqual(observed, expected, label) {
  if (observed !== expected) {
    throw new Error(
      `${label}: expected ${JSON.stringify(expected)}, observed ${JSON.stringify(observed)}`,
    );
  }
  return observed;
}

/**
 * The product's own lock serialization, parsed strictly.
 *
 * The writer emits a deterministic TOML subset: top-level scalar keys, then
 * `[[builds]]` with nested `[[builds.inputs]]` and `[builds.output]`, then
 * `[[modules]]`. This parser accepts exactly that shape and refuses anything
 * else, so a changed format is a named failure instead of a silent green run.
 * `profileDigest` is deliberately accepted here so the version-4 refusal can
 * name it rather than reporting a syntax error.
 */
export function parseLockDocument(text) {
  if (typeof text !== "string") {
    throw new Error("siralos.lock text must be a string");
  }
  const lock = { root: {}, builds: [], modules: [] };
  let table = lock.root;
  let tableName = "the root table";
  let allowed = LOCK_ROOT_KEYS;
  let build = null;
  let lineNumber = 0;
  const refuse = (message) => {
    throw new Error(`siralos.lock line ${lineNumber}: ${message}`);
  };
  for (const raw of text.split(/\r?\n/)) {
    lineNumber += 1;
    const line = raw.trim();
    if (line === "") {
      continue;
    }
    if (line.startsWith("[")) {
      if (line === "[[builds]]") {
        build = { inputs: [] };
        lock.builds.push(build);
        table = build;
        tableName = "a builds entry";
        allowed = LOCK_BUILD_KEYS;
        continue;
      }
      if (line === "[[builds.inputs]]") {
        if (build === null) {
          refuse("a builds.inputs entry appears before any builds entry");
        }
        const input = {};
        build.inputs.push(input);
        table = input;
        tableName = "a builds.inputs entry";
        allowed = LOCK_INPUT_KEYS;
        continue;
      }
      if (line === "[builds.output]") {
        if (build === null) {
          refuse("a builds.output entry appears before any builds entry");
        }
        if (build.output !== undefined) {
          refuse("a builds entry declares more than one output");
        }
        build.output = {};
        table = build.output;
        tableName = "a builds.output entry";
        allowed = LOCK_OUTPUT_KEYS;
        continue;
      }
      if (line === "[[modules]]") {
        const module = {};
        lock.modules.push(module);
        table = module;
        tableName = "a modules entry";
        allowed = LOCK_MODULE_KEYS;
        continue;
      }
      refuse(`unexpected table header ${JSON.stringify(line)}`);
    }
    const assignment = /^([A-Za-z][A-Za-z0-9]*) = (.+)$/.exec(line);
    if (assignment === null) {
      refuse("not a key/value line");
    }
    const key = assignment[1];
    if (!allowed.has(key)) {
      refuse(`unexpected key ${JSON.stringify(key)} in ${tableName}`);
    }
    if (Object.hasOwn(table, key)) {
      refuse(`duplicate key ${JSON.stringify(key)} in ${tableName}`);
    }
    table[key] = parseLockValue(assignment[2], refuse, key);
  }
  for (const [index, entry] of lock.builds.entries()) {
    if (entry.output === undefined) {
      throw new Error(`siralos.lock builds[${index}] declares no output`);
    }
  }
  return lock;
}

/** One scalar value of the lock subset: a basic string or an integer. */
function parseLockValue(raw, refuse, key) {
  if (raw.startsWith('"')) {
    if (raw.length < 2 || !raw.endsWith('"')) {
      refuse(`the value of ${JSON.stringify(key)} is not a closed string`);
    }
    try {
      return JSON.parse(raw);
    } catch {
      refuse(`the value of ${JSON.stringify(key)} is not a valid string`);
    }
  }
  if (/^-?\d+$/.test(raw)) {
    return Number(raw);
  }
  return refuse(`the value of ${JSON.stringify(key)} is neither a string nor an integer`);
}

/**
 * Check one parsed lock against the composition this script staged.
 *
 * The expectations come from the build proof and the staged declaration, never
 * from the lock itself, so the check cannot pass by agreeing with what it is
 * checking.
 */
export function assertLockShape(lock, expected) {
  const root = lock.root;
  expectEqual(root.schemaVersion, LOCK_SCHEMA_VERSION, "schemaVersion");
  if (Object.hasOwn(root, "profileDigest")) {
    throw new Error(
      `profileDigest: schema version ${LOCK_SCHEMA_VERSION} does not bind a profile digest, ` +
        "but the lock carries one",
    );
  }
  if (Object.hasOwn(root, "layoutDigest")) {
    throw new Error(
      "layoutDigest: an isolated fresh home declares no desktop layout, but the lock binds one",
    );
  }
  expectEqual(root.renderer, expected.renderer, "renderer");
  expectEqual(root.hostVersion, expected.hostVersion, "hostVersion");
  // Shape only by design: the v4 canonical frame is the writer's own
  // derivation (it recomputes from the parsed identities and refuses a
  // mismatch before staging), so re-implementing that frame here would add a
  // second source of truth rather than evidence. The two roots agreeing
  // byte-for-byte is what this proof compares.
  requireDigest(root.lockDigest, "lockDigest");
  requireDigest(root.guidanceDigest, "guidanceDigest");

  expectEqual(lock.modules.length, 1, "modules length");
  const module = lock.modules[0];
  expectEqual(module.id, expected.moduleId, "modules[0].id");
  expectEqual(module.path, MODULE_PATH, "modules[0].path");
  expectEqual(module.digest, expected.artifactDigest, "modules[0].digest");

  expectEqual(lock.builds.length, 1, "builds length");
  const build = lock.builds[0];
  expectEqual(build.moduleId, expected.moduleId, "builds[0].moduleId");
  expectEqual(build.recipe, expected.recipe, "builds[0].recipe");
  expectEqual(build.toolchain, expected.toolchain, "builds[0].toolchain");
  expectEqual(build.target, expected.target, "builds[0].target");
  expectEqual(build.output.path, expected.outputPath, "builds[0].output.path");
  expectEqual(build.output.digest, expected.artifactDigest, "builds[0].output.digest");
  expectEqual(module.digest, build.output.digest, "modules[0].digest vs builds[0].output.digest");

  expectEqual(build.inputs.length, expected.inputs.length, "builds[0].inputs length");
  for (const [index, declared] of expected.inputs.entries()) {
    const input = build.inputs[index];
    expectEqual(input.path, declared.path, `builds[0].inputs[${index}].path`);
    expectEqual(input.digest, declared.digest, `builds[0].inputs[${index}].digest`);
  }
  return {
    schemaVersion: root.schemaVersion,
    lockDigest: root.lockDigest,
    guidanceDigest: root.guidanceDigest,
    hostVersion: root.hostVersion,
    modules: lock.modules.length,
    builds: lock.builds.length,
    inputs: build.inputs.length,
  };
}

/** Compare two lock files byte-for-byte, reporting the first difference. */
export function compareLockBytes(left, right) {
  const leftDigest = sha256(left.bytes);
  const rightDigest = sha256(right.bytes);
  if (left.bytes.length !== right.bytes.length) {
    throw new Error(
      `lock size mismatch: ${left.label} ${left.bytes.length} bytes, ` +
        `${right.label} ${right.bytes.length} bytes`,
    );
  }
  if (!left.bytes.equals(right.bytes)) {
    const limit = Math.min(left.bytes.length, right.bytes.length);
    let offset = 0;
    while (offset < limit && left.bytes[offset] === right.bytes[offset]) {
      offset += 1;
    }
    throw new Error(
      `lock byte mismatch at offset ${offset}: ${left.label} ${leftDigest}, ` +
        `${right.label} ${rightDigest}`,
    );
  }
  return { bytes: left.bytes.length, sha256: leftDigest };
}

/**
 * Validate the two-root build proof summary this composition consumes.
 *
 * Only the fields the reconstruction depends on are read, and every one of
 * them is checked: a hand-written or stale summary must not be able to stand
 * in for a real two-root build.
 */
export function validateProofSummary(summary) {
  if (summary === null || typeof summary !== "object" || Array.isArray(summary)) {
    throw new Error("the build proof summary must be a JSON object");
  }
  expectEqual(summary.proof, "outline-two-root-build", "proof");
  const stage = requireString(summary.stage, "stage");
  if (!isAbsolute(stage)) {
    throw new Error(`stage must be an absolute path: ${stage}`);
  }
  if (isInsideRepository(resolve(stage))) {
    throw new Error(`the build proof stage is inside the repository: ${stage}`);
  }
  const toolchain = summary.toolchain;
  if (toolchain === null || typeof toolchain !== "object") {
    throw new Error("the build proof summary carries no toolchain identity");
  }
  const normalizedToolchain = {
    rustup: requireString(toolchain.rustup, "toolchain.rustup"),
    release: requireString(toolchain.release, "toolchain.release"),
    host: requireString(toolchain.host, "toolchain.host"),
    target: requireString(toolchain.target, "toolchain.target"),
  };
  expectEqual(normalizedToolchain.target, TARGET, "toolchain.target");

  if (!Array.isArray(summary.inputs) || summary.inputs.length === 0) {
    throw new Error("the build proof summary declares no inputs");
  }
  const seen = new Set();
  const inputs = summary.inputs.map((input, index) => {
    if (input === null || typeof input !== "object") {
      throw new Error(`inputs[${index}] must be an object`);
    }
    const path = requireString(input.path, `inputs[${index}].path`);
    const digest = requireDigest(input.sha256, `inputs[${index}].sha256`);
    if (path.includes("\\") || path.startsWith("/") || path.split("/").includes("..")) {
      throw new Error(`inputs[${index}].path must be a workspace-relative path: ${path}`);
    }
    if (seen.has(path)) {
      throw new Error(`inputs[${index}].path is declared more than once: ${path}`);
    }
    seen.add(path);
    return { path, digest };
  });

  if (!Array.isArray(summary.artifacts) || summary.artifacts.length !== CASES.length) {
    throw new Error(`the build proof summary must report exactly ${CASES.length} artifacts`);
  }
  const artifacts = summary.artifacts.map((artifact, index) => {
    if (artifact === null || typeof artifact !== "object") {
      throw new Error(`artifacts[${index}] must be an object`);
    }
    expectEqual(artifact.case, CASES[index], `artifacts[${index}].case`);
    if (!Number.isInteger(artifact.bytes) || artifact.bytes <= 0) {
      throw new Error(`artifacts[${index}].bytes must be a positive integer`);
    }
    return {
      case: artifact.case,
      bytes: artifact.bytes,
      sha256: requireDigest(artifact.sha256, `artifacts[${index}].sha256`),
    };
  });
  expectEqual(artifacts[1].sha256, artifacts[0].sha256, "artifact sha256 across the two roots");
  expectEqual(artifacts[1].bytes, artifacts[0].bytes, "artifact size across the two roots");
  expectEqual(
    artifacts[0].sha256,
    RECORDED_ARTIFACT.sha256,
    "artifact sha256 against the recorded expectation",
  );
  expectEqual(
    artifacts[0].bytes,
    RECORDED_ARTIFACT.bytes,
    "artifact size against the recorded expectation",
  );

  const recorded = summary.recordedExpectation;
  if (recorded === null || typeof recorded !== "object") {
    throw new Error("the build proof summary carries no recorded expectation");
  }
  expectEqual(recorded.sha256, artifacts[0].sha256, "recorded expectation sha256");
  expectEqual(recorded.bytes, artifacts[0].bytes, "recorded expectation bytes");
  expectEqual(summary.matchesRecordedExpectation, true, "matchesRecordedExpectation");

  return { stage, toolchain: normalizedToolchain, inputs, artifacts };
}

/** The workspace declaration: one module and its measured build recipe. */
export function renderModuleDeclaration({ artifactDigest, recipe, toolchain, target, inputs }) {
  const lines = [
    `[modules.${MODULE_ID}]`,
    `path = "${MODULE_PATH}"`,
    `digest = "sha256:${artifactDigest}"`,
    "",
    `[modules.${MODULE_ID}.build]`,
    `recipe = "${recipe}"`,
    `toolchain = "${toolchain}"`,
    `target = "${target}"`,
  ];
  for (const input of inputs) {
    lines.push(
      "",
      `[[modules.${MODULE_ID}.build.inputs]]`,
      `path = "${input.path}"`,
      `digest = "sha256:${input.digest}"`,
    );
  }
  lines.push(
    "",
    `[modules.${MODULE_ID}.build.output]`,
    `path = "${OUTPUT_PATH}"`,
    `digest = "sha256:${artifactDigest}"`,
    "",
  );
  return lines.join("\n");
}

/** The module folder manifest naming the package identity. */
export function renderModuleManifest({ artifactDigest }) {
  return [
    `id = "${MODULE_ID}"`,
    `digest = "${artifactDigest}"`,
    `abi = "${MODULE_ABI}"`,
    `component = "${COMPONENT_NAME}"`,
    "",
  ].join("\n");
}

/** The trusted user configuration granting the one module approval. */
export function renderUserConfig({ artifactDigest }) {
  const document = {
    moduleApproval: { id: MODULE_ID, abi: MODULE_ABI, digest: artifactDigest },
  };
  return `${JSON.stringify(document, null, 2)}\n`;
}

/**
 * Assertion ledger: one PASS line per executed check, FAIL then throw.
 *
 * The check's value is returned so the proof can reuse it; an optional
 * `describe` turns that value into the evidence printed on the PASS line.
 */
function verify(label, evaluate, describe) {
  try {
    const evidence = evaluate();
    const rendered = describe === undefined ? undefined : describe(evidence);
    const detail =
      rendered !== undefined
        ? ` (${rendered})`
        : typeof evidence === "string" || typeof evidence === "number"
          ? ` (${evidence})`
          : "";
    console.log(`PASS ${label}${detail}`);
    return evidence;
  } catch (error) {
    console.error(`FAIL ${label}: ${messageOf(error)}`);
    throw new Error(`assertion failed: ${label}`, { cause: error });
  }
}

let stageDirectory = null;
let scratchSequence = 0;

/**
 * Spawn one command with captured stdout and stderr.
 *
 * Both streams go to scratch files rather than pipes, so the proof also runs
 * where a sandbox denies pipe creation. A non-zero status is returned, not
 * thrown: the negative control expects one.
 */
function runCaptured(command, args, options = {}) {
  scratchSequence += 1;
  const base = join(stageDirectory, `capture-${process.pid}-${scratchSequence}`);
  const stdoutPath = `${base}.out`;
  const stderrPath = `${base}.err`;
  const stdoutDescriptor = openSync(stdoutPath, "w");
  const stderrDescriptor = openSync(stderrPath, "w");
  try {
    const result = spawnSync(command, args, {
      cwd: options.cwd,
      env: options.env,
      stdio: ["ignore", stdoutDescriptor, stderrDescriptor],
      encoding: "utf8",
    });
    if (result.error !== undefined) {
      throw new Error(`cannot run ${command}: ${result.error.message}`, { cause: result.error });
    }
    return {
      status: result.status,
      stdout: readFileSync(stdoutPath, "utf8"),
      stderr: readFileSync(stderrPath, "utf8"),
    };
  } finally {
    closeSync(stdoutDescriptor);
    closeSync(stderrDescriptor);
    rmSync(stdoutPath, { force: true });
    rmSync(stderrPath, { force: true });
  }
}

/** Run one command that must succeed, with inherited output. */
function runOrThrow(command, args, options = {}) {
  const result = spawnSync(command, args, {
    cwd: options.cwd,
    env: options.env,
    stdio: "inherit",
    encoding: "utf8",
  });
  if (result.error !== undefined) {
    throw new Error(`cannot run ${command}: ${result.error.message}`, { cause: result.error });
  }
  if (result.status !== 0) {
    throw new Error(`${[command, ...args].join(" ")} failed with status ${result.status}`);
  }
  return result;
}

function requestedSummaryPath(argv) {
  let summary = null;
  for (let index = 0; index < argv.length; index += 1) {
    const argument = argv[index];
    if (argument === "--summary") {
      if (summary !== null) {
        throw new Error("--summary was given more than once");
      }
      const value = argv[index + 1];
      if (value === undefined || value.startsWith("--")) {
        throw new Error("--summary requires a build proof summary path");
      }
      summary = resolve(value);
      index += 1;
      continue;
    }
    throw new Error(`unknown argument: ${argument}`);
  }
  return summary;
}

/** True when `path` is the repository root itself or beneath it. */
function isInsideRepository(path) {
  const candidate = path.toLowerCase();
  const root = REPOSITORY.toLowerCase();
  return candidate === root || candidate.startsWith(`${root}${sep}`);
}

function createStage() {
  const stage = mkdtempSync(join(tmpdir(), "siralos-outline-composition-"));
  if (isInsideRepository(stage)) {
    throw new Error(`refusing to write inside the repository: ${stage}`);
  }
  return stage;
}

function walkFiles(directory) {
  const files = [];
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) {
      files.push(...walkFiles(path));
    } else if (entry.isFile()) {
      files.push(path);
    }
  }
  return files;
}

/** The one proof summary the sibling build proof wrote into this stage. */
function findProofSummary(buildStage) {
  const matches = walkFiles(buildStage).filter((path) => path.endsWith(`${sep}proof-summary.json`));
  if (matches.length !== 1) {
    throw new Error(
      `expected exactly one proof-summary.json under ${buildStage}, observed ${matches.length}`,
    );
  }
  return matches[0];
}

function readProofSummary(path) {
  if (!existsSync(path)) {
    throw new Error(`the build proof summary does not exist: ${path}`);
  }
  let text;
  try {
    text = readFileSync(path, "utf8");
  } catch (error) {
    throw new Error(`cannot read the build proof summary ${path}: ${messageOf(error)}`, {
      cause: error,
    });
  }
  let summary;
  try {
    summary = JSON.parse(text);
  } catch (error) {
    throw new Error(`the build proof summary is not valid JSON: ${path}`, { cause: error });
  }
  return validateProofSummary(summary);
}

/** Run the sibling two-root build proof, then read the summary it wrote. */
function runBuildProof(buildStage) {
  mkdirSync(buildStage, { recursive: true });
  console.log(`running the two-root build proof (its temp root is ${buildStage})`);
  runOrThrow(process.execPath, [BUILD_PROOF], {
    cwd: REPOSITORY,
    env: { ...process.env, TMP: buildStage, TEMP: buildStage },
  });
  return readProofSummary(findProofSummary(buildStage));
}

/** Read both artifacts the proof summary describes and re-verify them. */
function verifyProofArtifacts(proof) {
  return proof.artifacts.map((artifact) => {
    const path = join(
      proof.stage,
      artifact.case,
      "target",
      proof.toolchain.target,
      "release",
      ARTIFACT_NAME,
    );
    if (!existsSync(path)) {
      throw new Error(`the build proof artifact is missing: ${path}`);
    }
    const bytes = readFileSync(path);
    const digest = sha256(bytes);
    if (digest !== artifact.sha256 || bytes.length !== artifact.bytes) {
      throw new Error(
        `artifact mismatch for ${artifact.case}: the summary declares ` +
          `${artifact.bytes} bytes sha256 ${artifact.sha256}, ` +
          `observed ${bytes.length} bytes sha256 ${digest}`,
      );
    }
    return { case: artifact.case, path, bytes, sha256: digest };
  });
}

/** Re-verify the example inputs against the digests the proof declared. */
function verifyExampleInputs(proof) {
  return proof.inputs.map((input) => {
    const path = join(EXAMPLE, ...input.path.split("/"));
    let bytes;
    try {
      bytes = readFileSync(path);
    } catch (error) {
      throw new Error(`cannot read the declared input ${input.path}: ${messageOf(error)}`, {
        cause: error,
      });
    }
    const digest = sha256(bytes);
    if (digest !== input.digest) {
      throw new Error(
        `declared input ${input.path} changed since the build proof: ` +
          `the summary declares ${input.digest}, observed ${digest}`,
      );
    }
    return { path: input.path, digest };
  });
}

/** Stage one independent composition root and its isolated home. */
function stageComposition({ root, artifact, toolchain, target, inputs }) {
  mkdirSync(root);
  const stagedInputs = inputs.map((input) => {
    const destination = join(root, ...input.path.split("/"));
    mkdirSync(dirname(destination), { recursive: true });
    writeFileSync(destination, readFileSync(join(EXAMPLE, ...input.path.split("/"))));
    const digest = sha256(readFileSync(destination));
    if (digest !== input.digest) {
      throw new Error(
        `staged input ${input.path} does not match the declared digest: ` +
          `expected ${input.digest}, observed ${digest}`,
      );
    }
    return { path: input.path, digest };
  });

  const componentDirectory = join(root, ...MODULE_PATH.split("/"));
  mkdirSync(componentDirectory, { recursive: true });
  const componentPath = join(componentDirectory, COMPONENT_NAME);
  writeFileSync(componentPath, artifact.bytes);
  const componentDigest = sha256(readFileSync(componentPath));
  if (componentDigest !== artifact.sha256) {
    throw new Error(
      `staged component does not match the artifact digest: ` +
        `expected ${artifact.sha256}, observed ${componentDigest}`,
    );
  }

  const declarationPath = join(root, "siralos.toml");
  writeFileSync(
    declarationPath,
    renderModuleDeclaration({
      artifactDigest: artifact.sha256,
      recipe: RECIPE,
      toolchain,
      target,
      inputs: stagedInputs,
    }),
    "utf8",
  );
  const manifestPath = join(componentDirectory, "module-manifest.toml");
  writeFileSync(manifestPath, renderModuleManifest({ artifactDigest: artifact.sha256 }), "utf8");

  const home = join(root, "home");
  mkdirSync(join(home, ".siralos"), { recursive: true });
  const configPath = join(home, ".siralos", "config.json");
  writeFileSync(configPath, renderUserConfig({ artifactDigest: artifact.sha256 }), "utf8");

  return {
    root,
    home,
    componentPath,
    componentDigest,
    declarationPath,
    manifestPath,
    configPath,
    inputs: stagedInputs,
    lockPath: join(root, LOCK_FILE_NAME),
  };
}

/** The environment every product run gets: the isolated home plus its cwd. */
function lockEnvironment(home) {
  const environment = { ...process.env };
  environment.USERPROFILE = home;
  environment.HOME = home;
  return environment;
}

/** Run `siralos lock` in one composition root. */
function runLock(entry) {
  return runCaptured(SIRALOS, ["lock"], { cwd: entry.root, env: lockEnvironment(entry.home) });
}

function readLock(entry) {
  if (!existsSync(entry.lockPath)) {
    throw new Error(`siralos lock wrote no ${LOCK_FILE_NAME} in ${entry.root}`);
  }
  const bytes = readFileSync(entry.lockPath);
  return { bytes, sha256: sha256(bytes), text: bytes.toString("utf8") };
}

function expectLockRun(result, label) {
  if (result.status !== 0) {
    throw new Error(
      `${label}: siralos lock exited ${result.status}: ` +
        `${(result.stderr || result.stdout).trim() || "no diagnostic"}`,
    );
  }
  if (!result.stdout.includes(LOCK_ADVISORY_LINE)) {
    throw new Error(`${label}: siralos lock did not report writing the advisory lock`);
  }
  return `exit 0, "${LOCK_ADVISORY_LINE}"`;
}

function binaryVersion() {
  const result = runCaptured(SIRALOS, ["--version"], { cwd: REPOSITORY, env: process.env });
  if (result.status !== 0) {
    throw new Error(`siralos --version exited ${result.status}`);
  }
  const match = /^siralos (\S+)\s*$/.exec(result.stdout);
  if (match === null) {
    throw new Error(
      `siralos --version printed an unexpected line: ${JSON.stringify(result.stdout)}`,
    );
  }
  return match[1];
}

/** Build the product binary only when it is absent, then report it. */
function ensureProductBinary() {
  if (process.platform !== "win32") {
    throw new Error("the advisory lock is Windows-only; refusing to claim a result on this host");
  }
  if (!existsSync(SIRALOS)) {
    console.log("building the product binary: cargo build --locked --bin siralos");
    runOrThrow("cargo", ["build", "--locked", "--bin", "siralos"], {
      cwd: REPOSITORY,
      // The proof is offline: a missing cached dependency is a named failure,
      // never a silent fetch.
      env: { ...process.env, CARGO_NET_OFFLINE: "true" },
    });
  }
  if (!existsSync(SIRALOS)) {
    throw new Error(`cargo build did not produce ${SIRALOS}`);
  }
  const metadata = statSync(SIRALOS);
  return { path: SIRALOS, bytes: metadata.size, version: binaryVersion() };
}

/** Flip one declared input byte in root B and re-run the lock writer. */
function negativeControl(entry) {
  const target = entry.inputs[0];
  const path = join(entry.root, ...target.path.split("/"));
  const original = readFileSync(path);
  const flipped = Buffer.from(original);
  flipped[0] ^= 0x01;
  const before = readLock(entry);
  let observed;
  try {
    writeFileSync(path, flipped);
    observed = runLock(entry);
  } finally {
    writeFileSync(path, original);
  }
  const after = readLock(entry);
  return { target, before, after, observed, restored: sha256(readFileSync(path)) };
}

function main() {
  const summaryPath = requestedSummaryPath(process.argv.slice(2));
  stageDirectory = createStage();
  console.log(`outline composition reconstruction proof (stage ${stageDirectory})`);

  const binary = verify(
    "the product binary is present and runs",
    () => ensureProductBinary(),
    (found) => `${found.path} ${found.bytes} bytes, siralos ${found.version}`,
  );

  const proof =
    summaryPath === null
      ? verify("the two-root build proof ran", () =>
          runBuildProof(join(stageDirectory, "build-proof")),
        )
      : verify(`the build proof summary ${summaryPath} is usable`, () =>
          readProofSummary(summaryPath),
        );
  console.log(
    `build proof: ${proof.artifacts.length} artifacts, toolchain ${proof.toolchain.rustup}, ` +
      `target ${proof.toolchain.target}, stage ${proof.stage}`,
  );

  const artifacts = verify(
    "both roots produced the recorded artifact bytes",
    () => {
      const verified = verifyProofArtifacts(proof);
      for (const artifact of verified) {
        console.log(
          `${artifact.case}: artifact sha256=${artifact.sha256} bytes=${artifact.bytes.length}`,
        );
      }
      return verified;
    },
    (verified) => `sha256=${verified[0].sha256} bytes=${verified[0].bytes.length}`,
  );
  const inputs = verify(
    "the declared inputs still match the example bytes",
    () => verifyExampleInputs(proof),
    (verified) => `${verified.length} inputs (${verified.map((input) => input.path).join(", ")})`,
  );

  const cases = CASES.map((label, index) => {
    const entry = stageComposition({
      root: join(stageDirectory, label),
      artifact: artifacts[index],
      toolchain: proof.toolchain.rustup,
      target: proof.toolchain.target,
      inputs,
    });
    console.log(`${label}: staged composition at ${entry.root} (home ${entry.home})`);
    return { label, entry };
  });

  for (const entry of cases) {
    entry.firstRun = runLock(entry.entry);
    verify(`${entry.label}: siralos lock writes the advisory lock`, () =>
      expectLockRun(entry.firstRun, entry.label),
    );
    entry.lock = readLock(entry.entry);
    console.log(`${entry.label}: first lock write sha256=${entry.lock.sha256}`);
  }

  for (const entry of cases) {
    entry.shape = verify(
      `${entry.label}: the lock is a version-4 composition of the measured build`,
      () => {
        return assertLockShape(parseLockDocument(entry.lock.text), {
          artifactDigest: artifacts[CASES.indexOf(entry.label)].sha256,
          moduleId: MODULE_ID,
          renderer: LOCK_RENDERER,
          hostVersion: binary.version,
          recipe: RECIPE,
          toolchain: proof.toolchain.rustup,
          target: proof.toolchain.target,
          outputPath: OUTPUT_PATH,
          inputs: entry.entry.inputs,
        });
      },
      (shape) =>
        `schemaVersion=${shape.schemaVersion} lockDigest=${shape.lockDigest} ` +
        `modules=${shape.modules} builds=${shape.builds} inputs=${shape.inputs}`,
    );
  }

  const equal = verify("both locks are byte-identical", () =>
    compareLockBytes(
      { label: cases[0].label, bytes: cases[0].lock.bytes },
      { label: cases[1].label, bytes: cases[1].lock.bytes },
    ),
  );
  console.log(`locks byte-identical: sha256=${equal.sha256} bytes=${equal.bytes}`);

  verify("both locks bind the same guidance digest", () => {
    expectEqual(
      cases[1].shape.guidanceDigest,
      cases[0].shape.guidanceDigest,
      "guidanceDigest across the two roots",
    );
    return `guidanceDigest=${cases[0].shape.guidanceDigest}`;
  });

  verify(
    "modules[0].digest == builds[0].output.digest == the artifact digest in both locks",
    () => {
      for (const entry of cases) {
        const parsed = parseLockDocument(entry.lock.text);
        expectEqual(parsed.modules[0].digest, artifacts[0].sha256, `${entry.label}: module digest`);
        expectEqual(
          parsed.builds[0].output.digest,
          artifacts[0].sha256,
          `${entry.label}: build output digest`,
        );
      }
      return `sha256=${artifacts[0].sha256}`;
    },
  );

  for (const entry of cases) {
    verify(`${entry.label}: a re-run re-derives the identical lock (idempotent rewrite)`, () => {
      const result = runLock(entry.entry);
      expectLockRun(result, `${entry.label} re-run`);
      const again = readLock(entry.entry);
      if (!again.bytes.equals(entry.lock.bytes)) {
        throw new Error(
          `the re-run wrote different bytes: expected ${entry.lock.sha256}, ` +
            `observed ${again.sha256}`,
        );
      }
      return `exit 0, lock sha256 unchanged ${again.sha256}`;
    });
  }

  const control = negativeControl(cases[1].entry);
  verify("the negative control is refused (non-zero status)", () => {
    if (control.observed.status === 0) {
      throw new Error("a drifted declared input was accepted");
    }
    return `exit ${control.observed.status}`;
  });
  verify("the negative control reports the typed BUILD_INPUT_DRIFT code", () => {
    const diagnostic = control.observed.stderr;
    if (!diagnostic.includes("BUILD_INPUT_DRIFT")) {
      throw new Error(
        `the refusal did not name BUILD_INPUT_DRIFT: ${JSON.stringify(diagnostic.trim())}`,
      );
    }
    if (!diagnostic.includes(control.target.path)) {
      throw new Error(
        `the refusal did not name the drifted input ${control.target.path}: ` +
          `${JSON.stringify(diagnostic.trim())}`,
      );
    }
    return JSON.stringify(diagnostic.trim());
  });
  verify("the negative control leaves root-b's lock byte-unchanged", () => {
    if (control.before.sha256 !== control.after.sha256) {
      throw new Error(
        `the refused run rewrote the lock: expected ${control.before.sha256}, ` +
          `observed ${control.after.sha256}`,
      );
    }
    return `sha256=${control.after.sha256}`;
  });
  verify(`the negative control's input byte is restored`, () => {
    expectEqual(
      control.restored,
      control.target.digest,
      `restored digest of ${control.target.path}`,
    );
    return `${control.target.path} sha256=${control.restored}`;
  });

  verify("root-b re-derives the identical lock after the revert", () => {
    const result = runLock(cases[1].entry);
    expectLockRun(result, "root-b after the revert");
    const again = readLock(cases[1].entry);
    if (!again.bytes.equals(cases[1].lock.bytes)) {
      throw new Error(
        `root-b did not re-derive the identical lock: expected ${cases[1].lock.sha256}, ` +
          `observed ${again.sha256}`,
      );
    }
    return `sha256=${again.sha256}`;
  });

  console.log("");
  console.log("report:");
  console.log(`  artifact       sha256=${artifacts[0].sha256} bytes=${artifacts[0].bytes.length}`);
  console.log(
    `  root-a lock    sha256=${cases[0].lock.sha256} lockDigest=${cases[0].shape.lockDigest}`,
  );
  console.log(
    `  root-b lock    sha256=${cases[1].lock.sha256} lockDigest=${cases[1].shape.lockDigest}`,
  );
  console.log(`  comparison     identical (${equal.bytes} bytes, sha256 ${equal.sha256})`);
  console.log(`  stage          ${stageDirectory}`);
  console.log("outline composition reconstruction proof: PASS");
}

const invokedDirectly =
  process.argv[1] !== undefined &&
  resolve(process.argv[1]).toLowerCase() === fileURLToPath(import.meta.url).toLowerCase();
if (invokedDirectly) {
  try {
    main();
  } catch (error) {
    console.error(`outline-composition-two-root: ${messageOf(error)}`);
    process.exitCode = 1;
  }
}
