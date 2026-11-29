/**
 * Controlled two-root build proof for the reference rust-source-outline
 * component (delivery item 4, slice B).
 *
 * This is an opt-in developer proof (`npm run proof:outline-build`), not part
 * of `npm run check`, and it never writes inside the repository: both build
 * roots and the proof summary live under the system temp directory.
 *
 * Every step fails closed with the expected and observed values named:
 *
 *   1. the four checked-in input digests, before anything is copied;
 *   2. the pinned toolchain identity (release, commit, host) and the
 *      wasm32-wasip2 target;
 *   3. a vendored dependency tree per root from the locked offline crates,
 *      each canonicalised into a sorted relPath-NUL-sha256 manifest that must
 *      match across the two roots (exactly 36 crates);
 *   4. one offline locked release per root from its own vendor tree, with an
 *      empty CARGO_HOME, a relative .cargo source replacement, RUSTFLAGS
 *      cleared and a single stable /build source remap;
 *   5. artifact equality by size, SHA-256 and raw bytes, a scan of both
 *      artifacts for embedded build-host path text, and the digest recorded
 *      for this package in ROADMAP.md (lines 2956-2958).
 *
 * The script prints both digests and the proof-summary.json path.
 * `--toolchain <name>` only exists so the identity check can be shown
 * refusing a different host; the same identity assertions apply either way.
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  closeSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  readdirSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPOSITORY = join(HERE, "..", "..");
const EXAMPLE = join(REPOSITORY, "examples", "rust-source-outline");
const TARGET = "wasm32-wasip2";
const ARTIFACT_NAME = "siralos_rust_source_outline.wasm";
const PINNED_TOOLCHAIN = "1.97.1-x86_64-pc-windows-gnu";
const PINNED_RUSTC = {
  release: "1.97.1",
  commit: "8bab26f4f",
  host: "x86_64-pc-windows-gnu",
};
const EXPECTED_INPUTS = [
  {
    path: "Cargo.toml",
    sha256: "e3020f2a064f5ff6c48f04ec372442921627c7ed3c21587523d6905405c3e991",
  },
  {
    path: "Cargo.lock",
    sha256: "50df6fc0b19c3906a53d368b13c10accd97c9ab061cf182ccab47f03a40140d3",
  },
  {
    path: "src/lib.rs",
    sha256: "771aa1fcd359cd1211b9f86d6e9974cc3e5262d9ab126ae4e9a92fcd73b59062",
  },
  {
    path: "wit/rust-source-outline.wit",
    sha256: "a134b8b792ad294cfb58705bba40d7c4fd998f5a89373763dce8d7602b336bf9",
  },
];
const EXPECTED_CRATES = 36;
const RECORDED_ARTIFACT = {
  bytes: 888410,
  sha256: "bb0e9c62aac8b57816bdcf2a398084b0de79966a657e556ffb8ae74bb78db1a7",
};
const FORBIDDEN_PATH_TEXT = ["C:\\Users", "/home/", ".cargo"];
const VENDOR_CONFIG = [
  "[source.crates-io]",
  'replace-with = "vendored-sources"',
  "",
  "[source.vendored-sources]",
  'directory = "vendor"',
  "",
  "[net]",
  "offline = true",
  "",
].join("\n");

function messageOf(error) {
  return error instanceof Error ? error.message : String(error);
}

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function run(command, args, options = {}) {
  const result = spawnSync(command, args, {
    cwd: options.cwd,
    env: options.env,
    stdio: options.stdio ?? "inherit",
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

let captureCount = 0;

/**
 * Read a short command's standard output through a scratch file instead of a
 * pipe, so the proof also runs where a sandbox denies pipe creation.
 */
function capture(command, args) {
  captureCount += 1;
  const path = join(tmpdir(), `siralos-outline-capture-${process.pid}-${captureCount}.txt`);
  const descriptor = openSync(path, "w");
  let output;
  try {
    run(command, args, { stdio: ["ignore", descriptor, "inherit"] });
    output = readFileSync(path, "utf8");
  } finally {
    closeSync(descriptor);
    rmSync(path, { force: true });
  }
  return output;
}

function requestedToolchain() {
  const flag = "--toolchain";
  const index = process.argv.indexOf(flag);
  if (index === -1) {
    return PINNED_TOOLCHAIN;
  }
  const value = process.argv[index + 1];
  if (value === undefined || value.startsWith("--")) {
    throw new Error(`${flag} requires a toolchain name`);
  }
  return value;
}

/** Verify the four declared inputs against the recorded digests. */
function verifyInputs(base, label) {
  return EXPECTED_INPUTS.map((input) => {
    const path = join(base, input.path);
    let bytes;
    try {
      bytes = readFileSync(path);
    } catch (error) {
      throw new Error(`cannot read ${path}: ${messageOf(error)}`, { cause: error });
    }
    const digest = sha256(bytes);
    if (digest !== input.sha256) {
      throw new Error(
        `${label} input digest mismatch for ${input.path}: ` +
          `expected ${input.sha256}, observed ${digest}`,
      );
    }
    return { path: input.path, sha256: digest };
  });
}

/** Verify the toolchain identity and the target, not merely that rustc runs. */
function verifyToolchain(toolchain) {
  let version;
  try {
    version = capture("rustup", ["run", toolchain, "rustc", "-Vv"]);
  } catch (error) {
    throw new Error(
      `toolchain ${toolchain} is not usable: expected rustc ${PINNED_RUSTC.release} ` +
        `(${PINNED_RUSTC.commit}) host ${PINNED_RUSTC.host}; ${messageOf(error)}`,
      { cause: error },
    );
  }
  const fields = new Map();
  for (const line of version.split(/\r?\n/)) {
    const match = /^([a-z][a-z-]*): (.*)$/.exec(line);
    if (match !== null) {
      fields.set(match[1], match[2].trim());
    }
  }
  const release = fields.get("release") ?? "unknown";
  const commitHash = fields.get("commit-hash") ?? "unknown";
  const host = fields.get("host") ?? "unknown";
  if (release !== PINNED_RUSTC.release) {
    throw new Error(
      `toolchain ${toolchain} release mismatch: expected ${PINNED_RUSTC.release}, ` +
        `observed ${release}`,
    );
  }
  if (!commitHash.startsWith(PINNED_RUSTC.commit)) {
    throw new Error(
      `toolchain ${toolchain} commit mismatch: expected commit ${PINNED_RUSTC.commit}, ` +
        `observed ${commitHash}`,
    );
  }
  if (host !== PINNED_RUSTC.host) {
    throw new Error(
      `toolchain ${toolchain} host mismatch: expected ${PINNED_RUSTC.host}, observed ${host}`,
    );
  }
  const sysroot = capture("rustup", ["run", toolchain, "rustc", "--print", "sysroot"]).trim();
  const targetDirectory = join(sysroot, "lib", "rustlib", TARGET, "lib");
  if (!existsSync(targetDirectory)) {
    throw new Error(`toolchain ${toolchain} is missing the ${TARGET} target: ${targetDirectory}`);
  }
  return { rustup: toolchain, release, commitHash, host, target: TARGET };
}

function createStage() {
  const stage = mkdtempSync(join(tmpdir(), "siralos-outline-two-root-"));
  if (stage.toLowerCase().startsWith(`${REPOSITORY}${sep}`.toLowerCase())) {
    throw new Error(`refusing to write inside the repository: ${stage}`);
  }
  return stage;
}

function copyInputs(root) {
  for (const name of ["Cargo.toml", "Cargo.lock"]) {
    cpSync(join(EXAMPLE, name), join(root, name));
  }
  for (const name of ["src", "wit"]) {
    cpSync(join(EXAMPLE, name), join(root, name), { recursive: true });
  }
}

function vendorDependencies(root, toolchain) {
  run(
    "rustup",
    ["run", toolchain, "cargo", "vendor", "--versioned-dirs", "--locked", "--offline", "vendor"],
    { cwd: root },
  );
  return join(root, "vendor");
}

function walkFiles(directory) {
  const files = [];
  for (const entry of readdirSync(directory, { withFileTypes: true })) {
    const path = join(directory, entry.name);
    if (entry.isDirectory()) {
      files.push(...walkFiles(path));
    } else if (entry.isFile()) {
      files.push(path);
    } else {
      throw new Error(`unexpected non-regular vendor entry: ${path}`);
    }
  }
  return files;
}

function vendorManifest(vendorDirectory) {
  const entries = walkFiles(vendorDirectory)
    .map(
      (path) =>
        `${relative(vendorDirectory, path).split(sep).join("/")}\u0000${sha256(readFileSync(path))}`,
    )
    .sort();
  const crates = readdirSync(vendorDirectory, { withFileTypes: true }).filter((entry) =>
    entry.isDirectory(),
  ).length;
  return { entries, crates };
}

function describeEntry(entry) {
  return entry.replace("\u0000", " sha256=");
}

/** Require both vendor trees to hold the same canonical file manifest. */
export function compareVendorManifests(left, right) {
  for (const manifest of [left, right]) {
    if (manifest.crates !== EXPECTED_CRATES) {
      throw new Error(
        `vendor crate count mismatch for ${manifest.label}: ` +
          `expected ${EXPECTED_CRATES}, observed ${manifest.crates}`,
      );
    }
  }
  if (left.entries.length !== right.entries.length) {
    throw new Error(
      `vendor manifest length mismatch: ${left.label} ${left.entries.length} files, ` +
        `${right.label} ${right.entries.length} files`,
    );
  }
  for (let index = 0; index < left.entries.length; index += 1) {
    if (left.entries[index] !== right.entries[index]) {
      throw new Error(
        `vendor manifest mismatch: ${left.label} has ${describeEntry(left.entries[index])}, ` +
          `${right.label} has ${describeEntry(right.entries[index])}`,
      );
    }
  }
  return {
    crates: left.crates,
    files: left.entries.length,
    manifestSha256: sha256(Buffer.from(left.entries.join("\n"), "utf8")),
  };
}

function writeVendorConfig(root) {
  mkdirSync(join(root, ".cargo"), { recursive: true });
  writeFileSync(join(root, ".cargo", "config.toml"), VENDOR_CONFIG, "ascii");
  const cargoHome = join(root, "cargo-home");
  mkdirSync(cargoHome, { recursive: true });
  if (readdirSync(cargoHome).length !== 0) {
    throw new Error(`stage Cargo home is not empty: ${cargoHome}`);
  }
  return cargoHome;
}

function build(entry, toolchain) {
  const environment = { ...process.env };
  for (const name of Object.keys(environment)) {
    if (name.toUpperCase() === "RUSTFLAGS") {
      delete environment[name];
    }
  }
  Object.assign(environment, {
    CARGO_HOME: entry.cargoHome,
    CARGO_NET_OFFLINE: "true",
    CARGO_ENCODED_RUSTFLAGS: `--remap-path-prefix=${entry.root}=/build`,
  });
  console.log(
    `${entry.label}: cargo build --locked --offline --release --target ${TARGET} (CARGO_HOME empty, /build remap)`,
  );
  run(
    "rustup",
    [
      "run",
      toolchain,
      "cargo",
      "build",
      "--locked",
      "--offline",
      "--release",
      "--target",
      TARGET,
      "--manifest-path",
      join(entry.root, "Cargo.toml"),
      "--target-dir",
      join(entry.root, "target"),
    ],
    { cwd: entry.root, env: environment },
  );
}

function readArtifact(root, label) {
  const path = join(root, "target", TARGET, "release", ARTIFACT_NAME);
  if (!existsSync(path)) {
    throw new Error(`${label} build did not produce the expected artifact: ${path}`);
  }
  return { label, path, bytes: readFileSync(path) };
}

function firstDifference(left, right) {
  const limit = Math.min(left.length, right.length);
  for (let index = 0; index < limit; index += 1) {
    if (left[index] !== right[index]) {
      return index;
    }
  }
  return limit;
}

/** Compare two artifacts by size, SHA-256 and raw bytes. */
export function compareArtifacts(left, right) {
  const leftDigest = sha256(left.bytes);
  const rightDigest = sha256(right.bytes);
  if (left.bytes.length !== right.bytes.length) {
    throw new Error(
      `artifact size mismatch: ${left.label} ${left.bytes.length} bytes, ` +
        `${right.label} ${right.bytes.length} bytes`,
    );
  }
  if (leftDigest !== rightDigest) {
    throw new Error(
      `artifact digest mismatch: ${left.label} ${leftDigest}, ${right.label} ${rightDigest}`,
    );
  }
  if (!left.bytes.equals(right.bytes)) {
    throw new Error(
      `artifact byte mismatch at offset ${firstDifference(left.bytes, right.bytes)}: ` +
        `${left.label} and ${right.label} share a digest but not their bytes`,
    );
  }
  return { bytes: left.bytes.length, sha256: leftDigest };
}

/** Refuse an artifact that still names the machine that built it. */
export function scanArtifact(artifact) {
  const text = artifact.bytes.toString("latin1").toLowerCase();
  const findings = [];
  for (const needle of FORBIDDEN_PATH_TEXT) {
    const offset = text.indexOf(needle.toLowerCase());
    if (offset !== -1) {
      findings.push(`${JSON.stringify(needle)} at byte ${offset}`);
    }
  }
  if (findings.length > 0) {
    throw new Error(
      `artifact ${artifact.label} embeds build-host path text: ${findings.join(", ")}`,
    );
  }
}

/** Compare the two-root result with the digest recorded in ROADMAP.md. */
export function assertRecordedArtifact(artifact) {
  if (artifact.bytes !== RECORDED_ARTIFACT.bytes) {
    throw new Error(
      `artifact size mismatch against the recorded expectation: ` +
        `expected ${RECORDED_ARTIFACT.bytes} bytes, observed ${artifact.bytes} bytes`,
    );
  }
  if (artifact.sha256 !== RECORDED_ARTIFACT.sha256) {
    throw new Error(
      `artifact digest mismatch against the recorded expectation: ` +
        `expected ${RECORDED_ARTIFACT.sha256}, observed ${artifact.sha256}`,
    );
  }
}

function main() {
  const toolchainName = requestedToolchain();
  console.log(`outline two-root build proof: examples/rust-source-outline via ${toolchainName}`);

  const inputs = verifyInputs(EXAMPLE, "examples/rust-source-outline");
  for (const input of inputs) {
    console.log(`input ${input.path} sha256=${input.sha256}`);
  }
  const toolchain = verifyToolchain(toolchainName);
  console.log(
    `toolchain ${toolchain.release} (${toolchain.commitHash.slice(0, 9)}) ` +
      `host=${toolchain.host} target=${toolchain.target}`,
  );

  const stage = createStage();
  console.log(`stage ${stage}`);

  const cases = ["case-a", "case-b"].map((label) => {
    const root = join(stage, label);
    mkdirSync(root);
    copyInputs(root);
    verifyInputs(root, `${label} staged`);
    console.log(`${label}: vendoring the locked dependency tree`);
    const manifest = { label, ...vendorManifest(vendorDependencies(root, toolchainName)) };
    return { label, root, manifest, cargoHome: writeVendorConfig(root) };
  });
  const vendor = compareVendorManifests(cases[0].manifest, cases[1].manifest);
  console.log(
    `vendor manifests identical: ${vendor.crates} crates, ${vendor.files} files, ` +
      `manifest sha256=${vendor.manifestSha256}`,
  );

  const artifacts = cases.map((entry) => {
    build(entry, toolchainName);
    const artifact = readArtifact(entry.root, entry.label);
    scanArtifact(artifact);
    return artifact;
  });
  const equal = compareArtifacts(artifacts[0], artifacts[1]);

  const summary = {
    proof: "outline-two-root-build",
    generatedAt: new Date().toISOString(),
    stage,
    toolchain,
    inputs,
    vendor,
    artifacts: artifacts.map((artifact) => ({
      case: artifact.label,
      bytes: artifact.bytes.length,
      sha256: sha256(artifact.bytes),
    })),
    recordedExpectation: RECORDED_ARTIFACT,
    matchesRecordedExpectation:
      equal.bytes === RECORDED_ARTIFACT.bytes && equal.sha256 === RECORDED_ARTIFACT.sha256,
    pathScan: "no build-host path text found",
  };
  const summaryPath = join(stage, "proof-summary.json");
  writeFileSync(summaryPath, `${JSON.stringify(summary, null, 2)}\n`);

  console.log(`case-a sha256=${sha256(artifacts[0].bytes)} bytes=${artifacts[0].bytes.length}`);
  console.log(`case-b sha256=${sha256(artifacts[1].bytes)} bytes=${artifacts[1].bytes.length}`);
  console.log(`proof summary: ${summaryPath}`);

  assertRecordedArtifact(equal);
  console.log(`two-root digests equal: sha256=${equal.sha256} bytes=${equal.bytes}`);
}

const invokedDirectly =
  process.argv[1] !== undefined &&
  resolve(process.argv[1]).toLowerCase() === fileURLToPath(import.meta.url).toLowerCase();
if (invokedDirectly) {
  try {
    main();
  } catch (error) {
    console.error(`outline-two-root: ${messageOf(error)}`);
    process.exitCode = 1;
  }
}
