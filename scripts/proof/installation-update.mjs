/**
 * Installation-update proof (item-6 plan, slices I1 and I2).
 *
 * Opt-in (`npm run proof:installation-update`), Windows-only, and NOT part of
 * `npm run check`. It adds no product code and writes only under the system
 * temp directory; the repository's `git status` is compared before and after.
 *
 * What is proven, and which side each part belongs to:
 *
 *   Product protocol — existing CLI verbs, no new product code:
 *     --version     prints `siralos <manifest version>`;
 *     --help        exits 0 and prints usage;
 *     --cwd <copy> --print hello --json
 *                   returns one JSON record with a non-null answer and no
 *                   failure, reading the copied user state.
 *
 *   Harness decision — this script; the swap is not a product feature:
 *     selecting the two candidates, gating on the health check, copying the
 *     candidate beside the installed path, renaming the installed binary
 *     aside, renaming the candidate in, retaining the previous copy, refusing
 *     an unhealthy candidate, the interruption control, and every digest and
 *     byte comparison.
 *
 * Staged layout (all under the system temp directory):
 *
 *   installation/siralos.exe   a real debug build of this tree
 *   workspace/siralos.toml     minimal workspace document
 *   home/.siralos/config.json  the deterministic fake provider (no credential)
 *   home/.siralos/checkpoints/ the product-owned empty store root (see below)
 *
 * The child is bound to the copy with `--cwd <copy>/workspace`, a process
 * working directory of the same path, and USERPROFILE=<copy>/home. A sentinel
 * unregistered provider in a throwaway home proves the child reads the staged
 * home and not the operator's.
 *
 * The product creates its empty checkpoint-store directory under the user
 * state at session composition. A separate state control proves that on a
 * pristine home (one empty directory added, no file bytes); the staged home
 * then starts from that same state, exactly as a copied installation that has
 * run before does, so the before/after digest measures the health-check
 * protocol rather than the product's first-run initialization.
 *
 * Usage:
 *   node scripts/proof/installation-update.mjs [--keep] [--clean-build]
 *
 * Both candidates are built with `--locked --offline` into the temp target
 * directory: cargo either reuses the local cache or refuses, and never fetches.
 * A cold cache rebuilds both profiles (several minutes); a warm run is
 * seconds. The target directory stays under the temp root for the next run
 * unless `--clean-build` is passed. Every assertion prints PASS or FAIL, and
 * any failure exits non-zero.
 */
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  closeSync,
  copyFileSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  openSync,
  readFileSync,
  readSync,
  readdirSync,
  renameSync,
  rmSync,
  statSync,
  truncateSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPOSITORY = resolve(HERE, "..", "..");
const TEMP_ROOT = join(tmpdir(), "siralos-proof-installation-update");
const BUILD_DIRECTORY = join(TEMP_ROOT, "build");
const INSTALLED_NAME = "siralos.exe";
const STAGED_NAME = `${INSTALLED_NAME}.new`;
const PREVIOUS_NAME = `${INSTALLED_NAME}.previous`;
const TREE_ROOTS = ["installation", "workspace", "home"];
const WORKSPACE_DOCUMENT = "# Installation-update proof workspace: no modules, no profile table.\n";
const USER_CONFIG = {
  quality: { reviewProvider: "deterministic-fake" },
  provider: { provider: "deterministic-fake", model: "echo" },
};
const SENTINEL_PROVIDER = "proof-unregistered-provider";
const CAPTURE_ROOT = join(TEMP_ROOT, "captures");
let captureSequence = 0;
const TRUNCATED_BYTES = 64 * 1024;
const BUILD_TIMEOUT_MS = 30 * 60 * 1000;
const CHILD_TIMEOUT_MS = 2 * 60 * 1000;
const KEEP_STAGES = process.argv.includes("--keep");
const CLEAN_BUILD = process.argv.includes("--clean-build");

if (process.platform !== "win32") {
  console.error(
    "installation-update proof: Windows-only proof (siralos.exe, USERPROFILE, rename-based activation); nothing was run and nothing was written.",
  );
  process.exit(2);
}

class ProofError extends Error {}

const failures = [];
let passed = 0;

function messageOf(error) {
  return error instanceof Error ? error.message : String(error);
}

function verify(label, ok, detail) {
  const suffix = detail === undefined ? "" : ` — ${detail}`;
  if (ok) {
    passed += 1;
    console.log(`PASS  ${label}${suffix}`);
    return true;
  }
  failures.push(label);
  console.log(`FAIL  ${label}${suffix}`);
  return false;
}

function demand(label, ok, detail) {
  if (!verify(label, ok, detail)) {
    throw new ProofError(label);
  }
}

function sha256(bytes) {
  return createHash("sha256").update(bytes).digest("hex");
}

function sha256File(path) {
  const hash = createHash("sha256");
  const descriptor = openSync(path, "r");
  try {
    const buffer = Buffer.allocUnsafe(1024 * 1024);
    for (;;) {
      const read = readSync(descriptor, buffer, 0, buffer.length, null);
      if (read === 0) {
        break;
      }
      hash.update(buffer.subarray(0, read));
    }
  } finally {
    closeSync(descriptor);
  }
  return hash.digest("hex");
}

/** A safe digest detail: an absent file reports itself instead of throwing. */
function fileDetail(path) {
  return existsSync(path) ? `sha256 ${sha256File(path)}` : "file absent";
}

/** Exact byte comparison, read in bounded chunks so neither file is loaded whole. */
function filesIdentical(left, right) {
  if (!existsSync(left) || !existsSync(right)) {
    return false;
  }
  if (statSync(left).size !== statSync(right).size) {
    return false;
  }
  const leftDescriptor = openSync(left, "r");
  const rightDescriptor = openSync(right, "r");
  const leftBuffer = Buffer.allocUnsafe(1024 * 1024);
  const rightBuffer = Buffer.allocUnsafe(1024 * 1024);
  try {
    for (;;) {
      const leftRead = readSync(leftDescriptor, leftBuffer, 0, leftBuffer.length, null);
      const rightRead = readSync(rightDescriptor, rightBuffer, 0, rightBuffer.length, null);
      if (leftRead !== rightRead) {
        return false;
      }
      if (leftRead === 0) {
        return true;
      }
      if (!leftBuffer.subarray(0, leftRead).equals(rightBuffer.subarray(0, rightRead))) {
        return false;
      }
    }
  } finally {
    closeSync(leftDescriptor);
    closeSync(rightDescriptor);
  }
}

function isInsideRepository(candidate) {
  const parent = REPOSITORY.toLowerCase().replace(/[\\/]+$/u, "");
  const child = candidate.toLowerCase();
  return child === parent || child.startsWith(`${parent}${sep}`);
}

function manifestVersion() {
  const text = readFileSync(join(REPOSITORY, "Cargo.toml"), "utf8");
  const workspace = /\[workspace\.package\]([\s\S]*?)(?:\n\[|$)/u.exec(text);
  const version = workspace === null ? null : /version\s*=\s*"([^"]+)"/u.exec(workspace[1]);
  if (version === null) {
    throw new Error("Cargo.toml declares no [workspace.package] version");
  }
  return version[1];
}

/**
 * Run a child with stdout and stderr captured through files.
 *
 * Files, not pipes: the confined development sandbox on some hosts refuses
 * pipe-creating spawns, and this proof must run there unchanged. The capture
 * files live under the temp root and are removed immediately.
 */
function spawnCaptured(command, args, options) {
  mkdirSync(CAPTURE_ROOT, { recursive: true });
  const stamp = `${process.pid}-${Date.now()}-${captureSequence}`;
  captureSequence += 1;
  const stdoutPath = join(CAPTURE_ROOT, `${stamp}.stdout.txt`);
  const stderrPath = join(CAPTURE_ROOT, `${stamp}.stderr.txt`);
  const stdoutDescriptor = openSync(stdoutPath, "w");
  const stderrDescriptor = openSync(stderrPath, "w");
  let result;
  try {
    result = spawnSync(command, args, {
      cwd: options.cwd,
      env: options.env,
      timeout: options.timeoutMs,
      stdio: ["ignore", stdoutDescriptor, stderrDescriptor],
    });
  } finally {
    closeSync(stdoutDescriptor);
    closeSync(stderrDescriptor);
  }
  const stdout = readFileSync(stdoutPath, "utf8");
  const stderr = readFileSync(stderrPath, "utf8");
  rmSync(stdoutPath, { force: true });
  rmSync(stderrPath, { force: true });
  return {
    status: result.status,
    stdout,
    stderr,
    spawnError: result.error === undefined ? null : messageOf(result.error),
  };
}

function git(args) {
  const result = spawnCaptured("git", args, { cwd: REPOSITORY });
  if (result.status !== 0) {
    throw new Error(
      `git ${args.join(" ")} failed (${result.spawnError ?? `exit ${result.status}`}): ${result.stderr.trim()}`,
    );
  }
  return result.stdout.trim();
}

function runChild(binary, args, options) {
  return spawnCaptured(binary, args, {
    cwd: options.cwd,
    env: { ...process.env, USERPROFILE: options.home, HOME: options.home },
    timeoutMs: CHILD_TIMEOUT_MS,
  });
}

function describeChildFailure(result, record) {
  const parts = [];
  if (result.spawnError !== null) {
    parts.push(`spawn: ${result.spawnError}`);
  }
  parts.push(`exit ${result.status === null ? "none" : result.status}`);
  if (record !== null) {
    parts.push(
      `record failure=${JSON.stringify(record.failure)} answer=${JSON.stringify(record.answer)}`,
    );
  }
  const stderr = result.stderr.trim().split(/\r?\n/u)[0] ?? "";
  if (stderr !== "") {
    parts.push(`stderr ${JSON.stringify(stderr.slice(0, 160))}`);
  }
  if (record === null && result.status === 0 && result.stdout.trim() !== "") {
    parts.push(`stdout ${JSON.stringify(result.stdout.trim().slice(0, 160))}`);
  }
  return parts.join("; ");
}

/**
 * The health check is a protocol of the product's existing verbs. It never
 * inspects the binary: it asks the binary itself.
 */
function health(binary, stage, expectedVersion) {
  const options = { cwd: stage.workspace, home: stage.home };

  const version = runChild(binary, ["--version"], options);
  const versionText = version.stdout.trim();
  const versionOk = version.status === 0 && versionText === `siralos ${expectedVersion}`;
  const versionDetail = versionOk ? `"${versionText}"` : describeChildFailure(version, null);

  const help = runChild(binary, ["--help"], options);
  const helpFirstLine = help.stdout.trim().split(/\r?\n/u)[0] ?? "";
  const helpOk = help.status === 0 && helpFirstLine !== "";
  const helpDetail = helpOk
    ? `exit 0 (${JSON.stringify(helpFirstLine)})`
    : describeChildFailure(help, null);

  const print = runChild(binary, ["--cwd", stage.workspace, "--print", "hello", "--json"], options);
  let record = null;
  try {
    record = JSON.parse(print.stdout);
  } catch {
    // A non-JSON stdout is a failed health check, not a parse error to report.
  }
  const printOk =
    print.status === 0 &&
    record !== null &&
    typeof record.answer === "string" &&
    record.answer.length > 0 &&
    record.failure === null;
  const printDetail = printOk
    ? `provider=${record.provider} model=${record.model} answer=${JSON.stringify(record.answer)} failure=null`
    : describeChildFailure(print, record);

  return {
    version: { ok: versionOk, detail: versionDetail },
    help: { ok: helpOk, detail: helpDetail },
    print: { ok: printOk, detail: printDetail },
    ok: versionOk && helpOk && printOk,
  };
}

function recordHealth(prefix, results) {
  verify(
    `${prefix}: --version prints the manifest version`,
    results.version.ok,
    results.version.detail,
  );
  verify(`${prefix}: --help exits 0`, results.help.ok, results.help.detail);
  verify(
    `${prefix}: headless --print hello --json returns a non-null answer with no failure`,
    results.print.ok,
    results.print.detail,
  );
}

function firstFailure(results) {
  for (const key of ["version", "help", "print"]) {
    if (!results[key].ok) {
      return `--${key} failed: ${results[key].detail}`;
    }
  }
  return "healthy";
}

function rootEntries(stage, rootName) {
  const base = join(stage.root, rootName);
  const entries = [];
  const visit = (directory) => {
    const children = readdirSync(directory, { withFileTypes: true }).sort((left, right) =>
      left.name.localeCompare(right.name),
    );
    for (const child of children) {
      const full = join(directory, child.name);
      const rel = `${rootName}/${relative(base, full).split(sep).join("/")}`;
      if (child.isDirectory()) {
        entries.push(`${rel}\tdir`);
        visit(full);
      } else if (child.isFile()) {
        entries.push(`${rel}\tfile\t${statSync(full).size}\t${sha256File(full)}`);
      } else {
        entries.push(`${rel}\tother`);
      }
    }
  };
  if (existsSync(base)) {
    visit(base);
  } else {
    entries.push(`${rootName}\tabsent`);
  }
  return entries;
}

function treeDigest(stage, roots) {
  const entries = roots.flatMap((root) => rootEntries(stage, root));
  return { entries, sha256: sha256(Buffer.from(entries.join("\n"), "utf8")) };
}

function sameDigest(left, right) {
  return left.sha256 === right.sha256;
}

function createStage(label, installedBinary) {
  const root = mkdtempSync(join(TEMP_ROOT, `stage-${label}-`));
  const installation = join(root, "installation");
  const workspace = join(root, "workspace");
  const home = join(root, "home");
  mkdirSync(installation, { recursive: true });
  mkdirSync(join(home, ".siralos"), { recursive: true });
  // The product creates this empty directory at session composition; a copied
  // installation that has run before already has it. The state control proves
  // that behavior on a pristine home before this fixture relies on it.
  mkdirSync(join(home, ".siralos", "checkpoints"), { recursive: true });
  mkdirSync(workspace, { recursive: true });
  writeFileSync(join(workspace, "siralos.toml"), WORKSPACE_DOCUMENT);
  writeFileSync(join(home, ".siralos", "config.json"), `${JSON.stringify(USER_CONFIG, null, 2)}\n`);
  copyFileSync(installedBinary, join(installation, INSTALLED_NAME));
  return {
    root,
    installation,
    workspace,
    home,
    installed: join(installation, INSTALLED_NAME),
  };
}

function installationBinaries(stage) {
  return readdirSync(stage.installation, { withFileTypes: true })
    .filter((entry) => entry.isFile() && entry.name.startsWith("siralos.exe"))
    .map((entry) => join(stage.installation, entry.name))
    .sort();
}

function buildCandidate(profileArgs) {
  const started = Date.now();
  const args = [
    "build",
    "--locked",
    "--offline",
    "--bin",
    "siralos",
    ...profileArgs,
    "--target-dir",
    BUILD_DIRECTORY,
  ];
  const result = spawnCaptured("cargo", args, {
    cwd: REPOSITORY,
    timeoutMs: BUILD_TIMEOUT_MS,
  });
  const elapsed = Date.now() - started;
  const output = `${result.stdout}${result.stderr}`.trim();
  const profile = profileArgs.includes("--release") ? "release" : "debug";
  const binary = join(BUILD_DIRECTORY, profile, INSTALLED_NAME);
  const profileFlag = profileArgs.join(" ") === "" ? "" : `${profileArgs.join(" ")} `;
  const label = `build: the ${profile} candidate is a real build of this tree (cargo build ${profileFlag}--bin siralos)`;
  if (result.status !== 0 || !existsSync(binary)) {
    const tail = output.split(/\r?\n/u).slice(-4).join(" | ");
    demand(label, false, `cargo exited ${result.status} after ${elapsed} ms: ${tail}`);
  }
  demand(label, true, `${statSync(binary).size} bytes, built in ${elapsed} ms`);
  return binary;
}

/** The harness's swap: health-gate the candidate, then the two renames. */
function swap(stage, candidate, expectedVersion) {
  const installed = join(stage.installation, INSTALLED_NAME);
  const staged = join(stage.installation, STAGED_NAME);
  const previous = join(stage.installation, PREVIOUS_NAME);
  copyFileSync(candidate, staged);
  const results = health(staged, stage, expectedVersion);
  if (!results.ok) {
    rmSync(staged, { force: true });
    return { refused: true, results, installed, staged, previous };
  }
  renameSync(installed, previous);
  renameSync(staged, installed);
  return { refused: false, results, installed, staged, previous };
}

function truncateCopy(source, destination) {
  copyFileSync(source, destination);
  truncateSync(destination, TRUNCATED_BYTES);
  return destination;
}

function runProof() {
  const stages = [];
  try {
    const version = manifestVersion();
    const head = git(["rev-parse", "HEAD"]);
    const statusBefore = git(["status", "--porcelain", "--untracked-files=all"]);
    const lockDigest = sha256File(join(REPOSITORY, "Cargo.lock"));

    console.log(`tree: HEAD ${head}`);
    console.log(`tree: manifest version ${version}, Cargo.lock sha256 ${lockDigest}`);
    console.log(
      `repository status before: ${statusBefore === "" ? "(clean)" : JSON.stringify(statusBefore)}`,
    );
    console.log(`temp root: siralos-proof-installation-update/ (system temp), build cache reused`);
    console.log("");

    if (isInsideRepository(TEMP_ROOT)) {
      throw new Error("the proof temp root resolves inside the repository; refusing");
    }
    mkdirSync(BUILD_DIRECTORY, { recursive: true });

    const debugBinary = buildCandidate([]);
    const releaseBinary = buildCandidate(["--release"]);
    const debugDigest = sha256File(debugBinary);
    const releaseDigest = sha256File(releaseBinary);
    verify(
      "candidates: the debug and release builds of the same tree differ in bytes",
      debugDigest !== releaseDigest && !filesIdentical(debugBinary, releaseBinary),
      `debug ${statSync(debugBinary).size} B sha256 ${debugDigest}; release ${statSync(releaseBinary).size} B sha256 ${releaseDigest}`,
    );

    const stage = createStage("main", debugBinary);
    stages.push(stage);
    demand(
      "stage: the installation, workspace, and home are copies under the system temp directory",
      existsSync(stage.installed) &&
        existsSync(join(stage.workspace, "siralos.toml")) &&
        existsSync(join(stage.home, ".siralos", "config.json")) &&
        !isInsideRepository(stage.root),
      "installation/, workspace/, home/",
    );
    const configPath = join(stage.home, ".siralos", "config.json");
    const configText = readFileSync(configPath, "utf8");
    const config = JSON.parse(configText);
    const usesFake =
      config.provider !== undefined &&
      config.provider.provider === "deterministic-fake" &&
      config.provider.model === "echo" &&
      config.quality.reviewProvider === "deterministic-fake";
    const noCredential = config.provider.credential === undefined && !configText.includes("key:");
    verify(
      "state: config.json selects the deterministic fake provider and holds no credential literal",
      usesFake && noCredential,
      `provider=${config.provider.provider} model=${config.provider.model} reviewProvider=${config.quality.reviewProvider}, credential absent`,
    );
    verify(
      "installation: the installed siralos.exe is the debug candidate byte for byte",
      filesIdentical(stage.installed, debugBinary),
      fileDetail(stage.installed),
    );

    const configSha256Before = sha256File(configPath);
    const before = treeDigest(stage, TREE_ROOTS);
    const debugHealth = health(debugBinary, stage, version);
    recordHealth("health (debug candidate on copied state)", debugHealth);
    const afterDebug = treeDigest(stage, TREE_ROOTS);
    verify(
      "digest: the whole copied installation tree (installation, workspace, home) is entry-for-entry unchanged before and after the health check",
      sameDigest(before, afterDebug),
      `before ${before.sha256}, after ${afterDebug.sha256}`,
    );
    verify(
      "digest: the staged home config.json is byte-identical before and after the health check",
      sha256File(configPath) === configSha256Before,
      `config sha256 ${configSha256Before}`,
    );
    const wrongVersion = health(debugBinary, stage, `${version}-not-the-manifest`);
    verify(
      "control: the version gate rejects a mismatched --version expectation while --help and the headless record pass",
      !wrongVersion.ok && !wrongVersion.version.ok && wrongVersion.help.ok && wrongVersion.print.ok,
      "the version expectation fails while --help and the headless record still pass",
    );

    const baseline = treeDigest(stage, TREE_ROOTS);
    const baselineWorkspaceHome = treeDigest(stage, ["workspace", "home"]);
    const releaseHealth = health(releaseBinary, stage, version);
    recordHealth("health (release candidate on copied state)", releaseHealth);
    const afterRelease = treeDigest(stage, TREE_ROOTS);
    verify(
      "digest: a second health check leaves the whole copied tree entry-for-entry identical",
      sameDigest(baseline, afterRelease),
      `before ${baseline.sha256}, after ${afterRelease.sha256}`,
    );

    const sentinelHome = mkdtempSync(join(TEMP_ROOT, "isolation-"));
    try {
      mkdirSync(join(sentinelHome, ".siralos"), { recursive: true });
      writeFileSync(
        join(sentinelHome, ".siralos", "config.json"),
        JSON.stringify({ quality: { reviewProvider: SENTINEL_PROVIDER } }),
      );
      const isolated = runChild(
        debugBinary,
        ["--cwd", stage.workspace, "--print", "hello", "--json"],
        { cwd: stage.workspace, home: sentinelHome },
      );
      verify(
        "isolation: the child reads the staged home (USERPROFILE) — the sentinel provider there is the refusal cause",
        isolated.status !== 0 && isolated.stderr.includes(SENTINEL_PROVIDER),
        isolated.status !== 0
          ? `refused with the sentinel provider named (exit ${isolated.status})`
          : describeChildFailure(isolated, null),
      );
    } finally {
      rmSync(sentinelHome, { recursive: true, force: true });
    }

    const stateControlRoot = mkdtempSync(join(TEMP_ROOT, "state-control-"));
    try {
      const pristineHome = join(stateControlRoot, "home");
      mkdirSync(join(pristineHome, ".siralos"), { recursive: true });
      writeFileSync(
        join(pristineHome, ".siralos", "config.json"),
        `${JSON.stringify(USER_CONFIG, null, 2)}\n`,
      );
      const pristineBefore = treeDigest({ root: stateControlRoot }, ["home"]);
      const pristineHealth = health(
        debugBinary,
        { root: stateControlRoot, workspace: stage.workspace, home: pristineHome },
        version,
      );
      recordHealth("health (state control on a pristine home)", pristineHealth);
      const pristineAfter = treeDigest({ root: stateControlRoot }, ["home"]);
      const pristineBeforeSet = new Set(pristineBefore.entries);
      const pristineAfterSet = new Set(pristineAfter.entries);
      const pristineAdded = pristineAfter.entries.filter((entry) => !pristineBeforeSet.has(entry));
      const pristineRemoved = pristineBefore.entries.filter(
        (entry) => !pristineAfterSet.has(entry),
      );
      verify(
        "state control: a pristine home gains exactly the product's empty checkpoint-store directory on the first session",
        pristineRemoved.length === 0 &&
          pristineAdded.length === 1 &&
          pristineAdded[0] === "home/.siralos/checkpoints\tdir",
        `added ${JSON.stringify(pristineAdded)}, removed ${JSON.stringify(pristineRemoved)}`,
      );
    } finally {
      rmSync(stateControlRoot, { recursive: true, force: true });
    }

    const swapResult = swap(stage, releaseBinary, version);
    recordHealth("health (release candidate beside the installed path)", swapResult.results);
    if (swapResult.refused) {
      verify(
        "activation: the harness renamed the installed debug binary aside and renamed the release candidate in",
        false,
        "the release candidate failed the health check, so the swap gate refused before the first rename",
      );
      throw new ProofError("activation refused: the release candidate failed the health check");
    }
    verify(
      "activation: the harness renamed the installed debug binary aside and renamed the release candidate in",
      existsSync(swapResult.installed) &&
        existsSync(swapResult.previous) &&
        !existsSync(swapResult.staged),
      `${INSTALLED_NAME} and ${PREVIOUS_NAME} present; ${STAGED_NAME} absent`,
    );
    verify(
      "activation: the retained previous copy is byte-identical to the debug candidate",
      filesIdentical(swapResult.previous, debugBinary),
      fileDetail(swapResult.previous),
    );
    verify(
      "activation: the installed path is byte-identical to the release candidate",
      filesIdentical(swapResult.installed, releaseBinary),
      fileDetail(swapResult.installed),
    );
    const activatedHealth = health(swapResult.installed, stage, version);
    recordHealth("health (activated installation)", activatedHealth);
    verify(
      "activation: the installation holds exactly the activated binary and the retained previous copy",
      installationBinaries(stage).length === 2 &&
        installationBinaries(stage).some((path) => path.endsWith(INSTALLED_NAME)) &&
        installationBinaries(stage).some((path) => path.endsWith(PREVIOUS_NAME)),
      installationBinaries(stage)
        .map((path) => relative(stage.root, path).split(sep).join("/"))
        .join(", "),
    );
    const afterActivation = treeDigest(stage, ["workspace", "home"]);
    verify(
      "digest: activation left the workspace and home untouched",
      sameDigest(afterActivation, baselineWorkspaceHome),
      `before ${baselineWorkspaceHome.sha256}, after ${afterActivation.sha256}`,
    );

    const controls = createStage("controls", debugBinary);
    stages.push(controls);
    const controlsHealth = health(controls.installed, controls, version);
    recordHealth("health (control installation, debug candidate)", controlsHealth);
    const controlsBefore = treeDigest(controls, ["installation", "workspace"]);

    const truncated = truncateCopy(releaseBinary, join(controls.root, "siralos-truncated.exe"));
    verify(
      "negative control: the truncated candidate is not a complete binary",
      statSync(truncated).size === TRUNCATED_BYTES && !filesIdentical(truncated, releaseBinary),
      `${TRUNCATED_BYTES} bytes of ${statSync(releaseBinary).size}, sha256 ${sha256File(truncated)}`,
    );
    const truncatedHealth = health(truncated, controls, version);
    verify(
      "negative control: the truncated candidate fails the health check",
      !truncatedHealth.ok,
      firstFailure(truncatedHealth),
    );
    verify(
      "negative control: every health verb fails on the truncated candidate",
      !truncatedHealth.version.ok && !truncatedHealth.help.ok && !truncatedHealth.print.ok,
      "version, help, and headless print all fail",
    );
    const refused = swap(controls, truncated, version);
    verify(
      "negative control: the harness refuses the swap before the first rename",
      refused.refused && !existsSync(refused.previous) && !existsSync(refused.staged),
      firstFailure(refused.results),
    );
    verify(
      "negative control: the installed bytes stay byte-identical to the debug candidate",
      filesIdentical(controls.installed, debugBinary) &&
        sameDigest(controlsBefore, treeDigest(controls, ["installation", "workspace"])),
      `${fileDetail(controls.installed)}; installation and workspace digests unchanged`,
    );
    const refusedHealth = health(controls.installed, controls, version);
    recordHealth("health (installed binary after the refusal)", refusedHealth);

    const beforeInterruption = treeDigest(controls, ["installation", "workspace"]);
    const previousPath = join(controls.installation, PREVIOUS_NAME);
    renameSync(controls.installed, previousPath);
    const missingInstalled = runChild(controls.installed, ["--version"], {
      cwd: controls.workspace,
      home: controls.home,
    });
    const binaries = installationBinaries(controls);
    verify(
      "interruption: only the first rename was performed; the current path is absent",
      !existsSync(controls.installed) && missingInstalled.status === null,
      `${INSTALLED_NAME} absent; running it fails to spawn`,
    );
    verify(
      "interruption: exactly one complete binary exists and it is the moved-aside copy",
      binaries.length === 1 && binaries[0].endsWith(PREVIOUS_NAME),
      binaries.map((path) => relative(controls.root, path).split(sep).join("/")).join(", "),
    );
    const interruptedHealth = health(previousPath, controls, version);
    recordHealth("health (moved-aside copy during the interruption)", interruptedHealth);

    renameSync(previousPath, controls.installed);
    verify(
      "interruption: restoring by rename returns the debug candidate byte for byte",
      existsSync(controls.installed) && filesIdentical(controls.installed, debugBinary),
      fileDetail(controls.installed),
    );
    const restoredHealth = health(controls.installed, controls, version);
    recordHealth("health (restored installation)", restoredHealth);
    verify(
      "digest: the interruption and restore returned the control installation and workspace exactly",
      sameDigest(beforeInterruption, treeDigest(controls, ["installation", "workspace"])) &&
        installationBinaries(controls).length === 1,
      `digest ${beforeInterruption.sha256}, exactly one binary`,
    );

    const statusAfter = git(["status", "--porcelain", "--untracked-files=all"]);
    verify(
      "repository: the proof left git status identical (it wrote only under the temp directory)",
      statusAfter === statusBefore,
      statusAfter === statusBefore
        ? statusAfter === ""
          ? "status unchanged (clean)"
          : `status unchanged (${JSON.stringify(statusAfter)})`
        : `before ${JSON.stringify(statusBefore)}, after ${JSON.stringify(statusAfter)}`,
    );

    console.log("");
    console.log("Product protocol (existing verbs; no new product code):");
    console.log("  --version                   -> siralos <manifest version>");
    console.log("  --help                      -> exit 0, usage printed");
    console.log("  --cwd <copy> --print hello --json");
    console.log("                              -> one JSON record, non-null answer, null failure");
    console.log("Harness decision (this script; the swap is not a product feature):");
    console.log("  build the two candidates, gate the swap on the health check, copy beside,");
    console.log("  rename aside, rename in, retain the previous copy, refuse an unhealthy");
    console.log("  candidate, interrupt and restore by rename, and take every digest.");
    console.log("");
  } finally {
    for (const stage of stages) {
      if (KEEP_STAGES) {
        console.log(`stage kept: ${stage.root}`);
      } else {
        rmSync(stage.root, { recursive: true, force: true });
      }
    }
    if (CLEAN_BUILD) {
      rmSync(BUILD_DIRECTORY, { recursive: true, force: true });
      console.log("build cache removed");
    }
  }
}

try {
  runProof();
  const summary = failures.length === 0 ? "PASS" : "FAIL";
  console.log(
    `proof:installation-update ${summary} — ${passed} assertions passed, ${failures.length} failed`,
  );
  if (failures.length > 0) {
    console.log(`failed assertions: ${failures.join("; ")}`);
    process.exit(1);
  }
} catch (error) {
  console.log("");
  console.log(
    `proof:installation-update FAIL — ${passed} assertions passed, ${failures.length} failed: ${messageOf(error)}`,
  );
  process.exit(1);
}
