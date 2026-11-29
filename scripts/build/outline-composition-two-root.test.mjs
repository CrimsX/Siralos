/**
 * Unit tests for the two-root composition proof's pure checks
 * (`scripts/build/outline-composition-two-root.mjs`).
 *
 * These tests never run the product, build anything, or touch the filesystem:
 * they pin the strict lock reader, the lock-shape assertions, the byte
 * comparison, the build-proof summary validation and the three staged
 * documents against fixtures, including the refusals the proof relies on.
 *
 * Deliberately one dependency-free process: `node --test` runs every file in a
 * child with piped stdio, which a restricted sandbox denies, so the suite
 * would be unrunnable exactly where the proof has to be demonstrated. Run it
 * with `npm run test:outline-composition` (still outside `npm run check`).
 */
import assert from "node:assert/strict";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { fileURLToPath } from "node:url";

import {
  assertLockShape,
  compareLockBytes,
  parseLockDocument,
  renderModuleDeclaration,
  renderModuleManifest,
  renderUserConfig,
  validateProofSummary,
} from "./outline-composition-two-root.mjs";

const ARTIFACT = "bb0e9c62aac8b57816bdcf2a398084b0de79966a657e556ffb8ae74bb78db1a7";
const GUIDANCE = "5d39529eebddec87c84fa009f8fdb6d8f9e7f0a818bf79ba1f2acd7e7bd2493c";
const LOCK_DIGEST = "2a3ddec89a98e30627b3893b3f5d87913fd0ec9826890d4df9f2768f1843b92e";
const TOOLCHAIN = "1.97.1-x86_64-pc-windows-gnu";
const HOST_VERSION = "0.0.0";
const INPUTS = [
  {
    path: "Cargo.toml",
    digest: "e3020f2a064f5ff6c48f04ec372442921627c7ed3c21587523d6905405c3e991",
  },
  {
    path: "Cargo.lock",
    digest: "50df6fc0b19c3906a53d368b13c10accd97c9ab061cf182ccab47f03a40140d3",
  },
  {
    path: "src/lib.rs",
    digest: "771aa1fcd359cd1211b9f86d6e9974cc3e5262d9ab126ae4e9a92fcd73b59062",
  },
  {
    path: "wit/rust-source-outline.wit",
    digest: "a134b8b792ad294cfb58705bba40d7c4fd998f5a89373763dce8d7602b336bf9",
  },
];

const EXPECTED = {
  artifactDigest: ARTIFACT,
  moduleId: "rust-outline",
  renderer: "tui",
  hostVersion: HOST_VERSION,
  recipe: "cargo-vendored/1",
  toolchain: TOOLCHAIN,
  target: "wasm32-wasip2",
  outputPath: "plugins/rust-outline/rust-outline.component.wasm",
  inputs: INPUTS,
};

const cases = [];
function test(name, run) {
  cases.push({ name, run });
}

/**
 * The exact serialization `write_workspace_lock` produces for this
 * composition, with single knobs to break one property at a time.
 */
function lockText(overrides = {}) {
  const {
    schemaVersion = 4,
    profileDigest,
    layoutDigest,
    moduleDigest = ARTIFACT,
    outputDigest = ARTIFACT,
    inputs = INPUTS,
    renderer = "tui",
    hostVersion = HOST_VERSION,
    extraRootKey,
  } = overrides;
  const lines = [`guidanceDigest = "${GUIDANCE}"`, `hostVersion = "${hostVersion}"`];
  if (profileDigest !== undefined) {
    lines.push(`profileDigest = "${profileDigest}"`);
  }
  if (layoutDigest !== undefined) {
    lines.push(`layoutDigest = "${layoutDigest}"`);
  }
  lines.push(
    `lockDigest = "${LOCK_DIGEST}"`,
    `renderer = "${renderer}"`,
    `schemaVersion = ${schemaVersion}`,
  );
  if (extraRootKey !== undefined) {
    lines.push(extraRootKey);
  }
  lines.push(
    "",
    "[[builds]]",
    'moduleId = "rust-outline"',
    'recipe = "cargo-vendored/1"',
    'target = "wasm32-wasip2"',
    `toolchain = "${TOOLCHAIN}"`,
  );
  for (const input of inputs) {
    lines.push("", "[[builds.inputs]]", `digest = "${input.digest}"`, `path = "${input.path}"`);
  }
  lines.push(
    "",
    "[builds.output]",
    `digest = "${outputDigest}"`,
    'path = "plugins/rust-outline/rust-outline.component.wasm"',
    "",
    "[[modules]]",
    `digest = "${moduleDigest}"`,
    'id = "rust-outline"',
    'path = "plugins/rust-outline"',
    "",
  );
  return lines.join("\n");
}

const SUMMARY = {
  proof: "outline-two-root-build",
  // Absolute on every platform, so this pure fixture does not make the suite
  // Windows-only.
  stage: join(tmpdir(), "siralos-outline-two-root-fixture"),
  toolchain: {
    rustup: TOOLCHAIN,
    release: "1.97.1",
    commitHash: "8bab26f4f",
    host: "x86_64-pc-windows-gnu",
    target: "wasm32-wasip2",
  },
  inputs: INPUTS.map((input) => ({ path: input.path, sha256: input.digest })),
  artifacts: [
    { case: "case-a", bytes: 888410, sha256: ARTIFACT },
    { case: "case-b", bytes: 888410, sha256: ARTIFACT },
  ],
  recordedExpectation: { bytes: 888410, sha256: ARTIFACT },
  matchesRecordedExpectation: true,
};

test("the strict reader accepts the shape the product writes", () => {
  const lock = parseLockDocument(lockText());
  assert.equal(lock.root.schemaVersion, 4);
  assert.equal(lock.root.renderer, "tui");
  assert.equal(lock.root.lockDigest, LOCK_DIGEST);
  assert.equal(lock.root.guidanceDigest, GUIDANCE);
  assert.equal(lock.builds.length, 1);
  assert.equal(lock.builds[0].moduleId, "rust-outline");
  assert.equal(lock.builds[0].inputs.length, INPUTS.length);
  assert.deepEqual(
    lock.builds[0].inputs.map((input) => input.path),
    INPUTS.map((input) => input.path),
    "the reader preserves the declared input order",
  );
  assert.equal(lock.builds[0].output.digest, ARTIFACT);
  assert.equal(lock.modules.length, 1);
  assert.equal(lock.modules[0].digest, ARTIFACT);
});

test("the shape assertion accepts a lock that agrees with the measured build", () => {
  const shape = assertLockShape(parseLockDocument(lockText()), EXPECTED);
  assert.equal(shape.schemaVersion, 4);
  assert.equal(shape.lockDigest, LOCK_DIGEST);
  assert.equal(shape.modules, 1);
  assert.equal(shape.builds, 1);
  assert.equal(shape.inputs, INPUTS.length);
});

test("the shape assertion refuses a schema version that is not 4", () => {
  assert.throws(
    () => assertLockShape(parseLockDocument(lockText({ schemaVersion: 3 })), EXPECTED),
    /schemaVersion: expected 4, observed 3/,
  );
});

test("the shape assertion refuses a profile digest", () => {
  assert.throws(
    () => assertLockShape(parseLockDocument(lockText({ profileDigest: "a".repeat(64) })), EXPECTED),
    /profileDigest: schema version 4 does not bind a profile digest/,
  );
});

test("the shape assertion refuses a desktop layout a fresh home cannot declare", () => {
  assert.throws(
    () => assertLockShape(parseLockDocument(lockText({ layoutDigest: "b".repeat(64) })), EXPECTED),
    /layoutDigest: an isolated fresh home declares no desktop layout/,
  );
});

test("the shape assertion refuses a module digest that is not the artifact", () => {
  assert.throws(
    () => assertLockShape(parseLockDocument(lockText({ moduleDigest: "c".repeat(64) })), EXPECTED),
    /modules\[0\]\.digest: expected "bb0e9c62/,
  );
});

test("the shape assertion refuses an output digest that is not the artifact", () => {
  assert.throws(
    () => assertLockShape(parseLockDocument(lockText({ outputDigest: "d".repeat(64) })), EXPECTED),
    /builds\[0\]\.output\.digest: expected "bb0e9c62/,
  );
});

test("the shape assertion refuses declared inputs in a different order", () => {
  const reordered = [INPUTS[1], INPUTS[0], INPUTS[2], INPUTS[3]];
  assert.throws(
    () => assertLockShape(parseLockDocument(lockText({ inputs: reordered })), EXPECTED),
    /builds\[0\]\.inputs\[0\]\.path: expected "Cargo.toml", observed "Cargo.lock"/,
  );
});

test("the shape assertion refuses a lock that is missing a declared input", () => {
  assert.throws(
    () => assertLockShape(parseLockDocument(lockText({ inputs: INPUTS.slice(0, 3) })), EXPECTED),
    /builds\[0\]\.inputs length: expected 4, observed 3/,
  );
});

test("the reader refuses an unknown root key", () => {
  assert.throws(
    () => parseLockDocument(lockText({ extraRootKey: 'signature = "forged"' })),
    /unexpected key "signature" in the root table/,
  );
});

test("the reader refuses a duplicate key", () => {
  const text = lockText().replace('renderer = "tui"', 'renderer = "tui"\nrenderer = "desktop"');
  assert.throws(() => parseLockDocument(text), /duplicate key "renderer" in the root table/);
});

test("the reader refuses a value that is neither a string nor an integer", () => {
  const text = lockText().replace('moduleId = "rust-outline"', "moduleId = rust-outline");
  assert.throws(
    () => parseLockDocument(text),
    /the value of "moduleId" is neither a string nor an integer/,
  );
});

test("the reader refuses a nested entry that appears before its parent", () => {
  assert.throws(
    () => parseLockDocument('[[builds.inputs]]\npath = "Cargo.toml"\n'),
    /a builds.inputs entry appears before any builds entry/,
  );
});

test("identical lock bytes compare equal", () => {
  const bytes = Buffer.from(lockText(), "utf8");
  const equal = compareLockBytes({ label: "root-a", bytes }, { label: "root-b", bytes });
  assert.equal(equal.bytes, bytes.length);
  assert.match(equal.sha256, /^[0-9a-f]{64}$/);
});

test("a single flipped lock byte is reported at its offset", () => {
  const left = Buffer.from(lockText(), "utf8");
  const right = Buffer.from(left);
  right[0] ^= 0x01;
  assert.throws(
    () => compareLockBytes({ label: "root-a", bytes: left }, { label: "root-b", bytes: right }),
    /lock byte mismatch at offset 0: root-a [0-9a-f]{64}, root-b [0-9a-f]{64}/,
  );
});

test("a lock of a different length is refused before any byte walk", () => {
  assert.throws(
    () =>
      compareLockBytes(
        { label: "root-a", bytes: Buffer.from("a\n", "utf8") },
        { label: "root-b", bytes: Buffer.from("a\n\n", "utf8") },
      ),
    /lock size mismatch: root-a 2 bytes, root-b 3 bytes/,
  );
});

test("the proof summary the build proof writes is accepted", () => {
  const proof = validateProofSummary(SUMMARY);
  assert.equal(proof.stage, SUMMARY.stage);
  assert.equal(proof.toolchain.rustup, TOOLCHAIN);
  assert.equal(proof.inputs.length, INPUTS.length);
  assert.equal(proof.artifacts.length, 2);
});

test("a proof summary whose roots disagree on the artifact is refused", () => {
  const summary = structuredClone(SUMMARY);
  summary.artifacts[1].sha256 = "e".repeat(64);
  assert.throws(
    () => validateProofSummary(summary),
    /artifact sha256 across the two roots: expected "bb0e9c62/,
  );
});

test("a proof summary whose artifact disagrees with the recorded expectation is refused", () => {
  const summary = structuredClone(SUMMARY);
  const other = "f".repeat(64);
  summary.artifacts[0].sha256 = other;
  summary.artifacts[1].sha256 = other;
  summary.recordedExpectation.sha256 = other;
  assert.throws(
    () => validateProofSummary(summary),
    /artifact sha256 against the recorded expectation: expected "bb0e9c62/,
  );
});

test("a proof summary that does not match the recorded expectation is refused", () => {
  const summary = structuredClone(SUMMARY);
  summary.matchesRecordedExpectation = false;
  assert.throws(
    () => validateProofSummary(summary),
    /matchesRecordedExpectation: expected true, observed false/,
  );
});

test("a proof summary staged inside the repository is refused", () => {
  const summary = structuredClone(SUMMARY);
  summary.stage = fileURLToPath(new URL("../../target/build-proof-fixture", import.meta.url));
  assert.throws(
    () => validateProofSummary(summary),
    /the build proof stage is inside the repository/,
  );
});

test("the staged declaration names exactly one module and its ordered inputs", () => {
  const declaration = renderModuleDeclaration({
    artifactDigest: ARTIFACT,
    recipe: "cargo-vendored/1",
    toolchain: TOOLCHAIN,
    target: "wasm32-wasip2",
    inputs: INPUTS,
  });
  const moduleTables = declaration
    .split("\n")
    .filter((line) => /^\[modules\.[a-z0-9-]+\]$/.test(line));
  assert.equal(moduleTables.length, 1);
  assert.equal(moduleTables[0], "[modules.rust-outline]");
  assert.ok(declaration.includes("[modules.rust-outline.build]"));
  for (const input of INPUTS) {
    assert.ok(declaration.includes(`path = "${input.path}"`), input.path);
    assert.ok(declaration.includes(`digest = "sha256:${input.digest}"`), input.path);
  }
  const positions = INPUTS.map((input) => declaration.indexOf(`path = "${input.path}"`));
  assert.deepEqual(
    positions,
    [...positions].sort((left, right) => left - right),
    "the declared inputs keep their order",
  );
  assert.ok(declaration.includes('path = "plugins/rust-outline/rust-outline.component.wasm"'));
  assert.equal(
    declaration.split(`digest = "sha256:${ARTIFACT}"`).length - 1,
    2,
    "the module digest and the output digest are both the artifact digest",
  );
});

test("the staged user configuration grants exactly the module tuple", () => {
  const document = JSON.parse(renderUserConfig({ artifactDigest: ARTIFACT }));
  assert.deepEqual(document, {
    moduleApproval: {
      id: "rust-outline",
      abi: "siralos:rust-source-outline@0.1.0",
      digest: ARTIFACT,
    },
  });
});

test("the staged module manifest names the package identity", () => {
  const manifest = renderModuleManifest({ artifactDigest: ARTIFACT });
  assert.equal(
    manifest,
    [
      'id = "rust-outline"',
      `digest = "${ARTIFACT}"`,
      'abi = "siralos:rust-source-outline@0.1.0"',
      'component = "rust-outline.component.wasm"',
      "",
    ].join("\n"),
  );
});

let failed = 0;
for (const { name, run } of cases) {
  try {
    run();
    console.log(`PASS ${name}`);
  } catch (error) {
    failed += 1;
    console.error(`FAIL ${name}: ${error instanceof Error ? error.message : String(error)}`);
  }
}
console.log("");
if (cases.length === 0) {
  console.error("no tests were registered");
  process.exitCode = 1;
} else if (failed === 0) {
  console.log(`${cases.length} tests passed`);
} else {
  console.error(`${failed} of ${cases.length} tests failed`);
  process.exitCode = 1;
}
