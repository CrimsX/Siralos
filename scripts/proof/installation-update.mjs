/**
 * Product-path installation-update proof for Phase 8 item 6.
 *
 * Opt-in (npm run proof:installation-update), Windows-only, and NOT part of
 * npm run check. There is no network dependence: the isolated home selects
 * the deterministic fake provider. It writes only under the system temp
 * directory and compares the repository's git status before and after.
 *
 * What is exercised, and which side each part belongs to:
 *
 *   Product protocol (the real product path; no new product code):
 *     siralos self install --entry <copy>    migrate a copied plain entry to
 *                                            the launcher, image store and
 *                                            generation-1 journal;
 *     siralos self build --stage <dir>      a real release build stage with
 *                                            its self-build receipt;
 *     siralos self activate --stage <dir>   called through the launcher: the
 *                                            running image targets its own
 *                                            journal (generation + 1, current =
 *                                            candidate, rollback = old current);
 *     siralos self rollback                 the launcher's exact command line
 *                                            commits generation + 1 back to the
 *                                            recorded rollback image;
 *     launcher automatic rollback           a corrupt current image triggers
 *                                            one journal CAS, a path-free stderr
 *                                            notice, and a clean JSON stdout;
 *     --version / --help / --print          the existing health verbs;
 *     durable conversation threads          an unscoped --stdio session saves,
 *                                            auto-resumes across the update, and
 *                                            headless --print does not touch it.
 *
 *   Harness decision (this script; not product features):
 *     building the two source binaries into a temporary target directory;
 *     copying the source siralos.exe separately so the entry is not the
 *     running process; the temp layout; every digest and byte comparison;
 *     truncating a copy of the candidate to prove a refusal before the journal
 *     changes; keeping an old-image --stdio process alive across activation;
 *     temporarily moving the revoked rollback image to prove selection; the
 *     corrupt-current trigger; and the citation-only list of existing tests.
 *
 * Usage:
 *   node scripts/proof/installation-update.mjs [--keep]
 *
 *   --keep   keep the run directory for inspection (default: remove it).
 *
 * Exit codes: 0 every assertion passed; 1 a proof assertion failed;
 * 2 a harness precondition (platform, tools, disk) failed.
 */
import { spawn, spawnSync } from "node:child_process";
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
  statfsSync,
  truncateSync,
  writeFileSync,
} from "node:fs";
import { homedir, tmpdir } from "node:os";
import { dirname, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPOSITORY = resolve(HERE, "..", "..");
const TEMP_PARENT = join(tmpdir(), "siralos-proof-installation-update");
const TREE_ROOTS = ["installation", "workspace", "home"];
const WORKSPACE_DOCUMENT = "# Installation-update proof workspace: no modules, no profile table.\n";
const USER_CONFIG = {
  quality: { reviewProvider: "deterministic-fake" },
  provider: { provider: "deterministic-fake", model: "echo" },
};
const TOOLCHAIN_CARGO_HOME = process.env.CARGO_HOME ?? join(homedir(), ".cargo");
const TOOLCHAIN_RUSTUP_HOME = process.env.RUSTUP_HOME ?? join(homedir(), ".rustup");
const BUILD_TIMEOUT_MS = 45 * 60 * 1000;
const CHILD_TIMEOUT_MS = 2 * 60 * 1000;
const SESSION_TIMEOUT_MS = 90 * 1000;
const KEEP = process.argv.includes("--keep");

if (process.platform !== "win32") {
  console.error(
    "installation-update proof: Windows-only proof (siralos.exe, USERPROFILE, launcher journal); nothing was run and nothing was written.",
  );
  process.exit(2);
}

class HarnessError extends Error {}
class ProofFailure extends Error {}

const failures = [];
let passed = 0;
const sessions = [];

function messageOf(error) {
  return error instanceof Error ? error.message : String(error);
}

function sleep(ms) {
  return new Promise((resolvePromise) => setTimeout(resolvePromise, ms));
}

function verify(label, ok, detail) {
  const suffix = detail === undefined ? "" : " — " + detail;
  if (ok) {
    passed += 1;
    console.log("PASS  " + label + suffix);
    return true;
  }
  failures.push(label);
  console.log("FAIL  " + label + suffix);
  return false;
}

function demand(label, ok, detail) {
  if (!verify(label, ok, detail)) {
    throw new ProofFailure(label);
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
  return child === parent || child.startsWith(parent + sep);
}

function manifestVersion() {
  const text = readFileSync(join(REPOSITORY, "Cargo.toml"), "utf8");
  const workspace = /\[workspace\.package\]([\s\S]*?)(?:\n\[|$)/u.exec(text);
  const version = workspace === null ? null : /version\s*=\s*"([^"]+)"/u.exec(workspace[1]);
  if (version === null) {
    throw new HarnessError("Cargo.toml declares no [workspace.package] version");
  }
  return version[1];
}

function diskFreeBytes() {
  try {
    const stats = statfsSync(TEMP_PARENT, { bigint: true });
    return Number(stats.bavail * stats.bsize);
  } catch {
    return null;
  }
}

function gib(bytes) {
  return (bytes / 1024 / 1024 / 1024).toFixed(2) + " GiB";
}

function directorySize(root) {
  if (!existsSync(root)) {
    return 0;
  }
  let total = 0;
  const stack = [root];
  while (stack.length > 0) {
    const directory = stack.pop();
    let entries;
    try {
      entries = readdirSync(directory, { withFileTypes: true });
    } catch {
      continue;
    }
    for (const entry of entries) {
      const full = join(directory, entry.name);
      if (entry.isDirectory()) {
        stack.push(full);
      } else if (entry.isFile()) {
        try {
          total += statSync(full).size;
        } catch {
          // A vanished build temporary is not part of the answer.
        }
      }
    }
  }
  return total;
}

let captureSequence = 0;
let captureRoot = null;

/**
 * Run one child with stdout and stderr captured through files and no console
 * window. Returns after the child exits.
 */
function spawnCaptured(command, args, options) {
  if (captureRoot === null) {
    throw new HarnessError("the capture root was not initialized");
  }
  mkdirSync(captureRoot, { recursive: true });
  const stamp = process.pid + "-" + Date.now() + "-" + captureSequence;
  captureSequence += 1;
  const stdoutPath = join(captureRoot, stamp + ".stdout.txt");
  const stderrPath = join(captureRoot, stamp + ".stderr.txt");
  const stdoutDescriptor = openSync(stdoutPath, "w");
  const stderrDescriptor = openSync(stderrPath, "w");
  const started = Date.now();
  let result;
  try {
    result = spawnSync(command, args, {
      cwd: options.cwd,
      env: options.env,
      timeout: options.timeoutMs,
      windowsHide: true,
      stdio: ["ignore", stdoutDescriptor, stderrDescriptor],
    });
  } finally {
    closeSync(stdoutDescriptor);
    closeSync(stderrDescriptor);
  }
  const elapsed = Date.now() - started;
  const stdout = readFileSync(stdoutPath, "utf8");
  const stderr = readFileSync(stderrPath, "utf8");
  rmSync(stdoutPath, { force: true });
  rmSync(stderrPath, { force: true });
  return {
    status: result.status,
    stdout,
    stderr,
    elapsed,
    spawnError: result.error === undefined ? null : messageOf(result.error),
  };
}

function git(args) {
  const result = spawnCaptured("git", args, { cwd: REPOSITORY });
  if (result.status !== 0) {
    throw new HarnessError(
      "git " +
        args.join(" ") +
        " failed (" +
        (result.spawnError === null ? "exit " + result.status : result.spawnError) +
        "): " +
        result.stderr.trim(),
    );
  }
  return result.stdout.trim();
}

function childEnvironment(home) {
  return {
    ...process.env,
    USERPROFILE: home,
    HOME: home,
    CARGO_HOME: TOOLCHAIN_CARGO_HOME,
    RUSTUP_HOME: TOOLCHAIN_RUSTUP_HOME,
  };
}

function runChild(binary, args, options) {
  return spawnCaptured(binary, args, {
    cwd: options.cwd,
    env: childEnvironment(options.home),
    timeoutMs: options.timeoutMs === undefined ? CHILD_TIMEOUT_MS : options.timeoutMs,
  });
}

function describeChildFailure(result, record) {
  const parts = [];
  if (result.spawnError !== null) {
    parts.push("spawn: " + result.spawnError);
  }
  parts.push("exit " + (result.status === null ? "none" : result.status));
  if (record !== null) {
    parts.push(
      "record failure=" +
        JSON.stringify(record.failure) +
        " answer=" +
        JSON.stringify(record.answer),
    );
  }
  const stderr = result.stderr.trim().split(/\r?\n/u)[0] ?? "";
  if (stderr !== "") {
    parts.push("stderr " + JSON.stringify(stderr.slice(0, 240)));
  }
  if (record === null && result.status === 0 && result.stdout.trim() !== "") {
    parts.push("stdout " + JSON.stringify(result.stdout.trim().slice(0, 240)));
  }
  return parts.join("; ");
}

function firstLine(text) {
  return text.trim().split(/\r?\n/u)[0] ?? "";
}

function tailOf(text, lines) {
  return text.trim().split(/\r?\n/u).slice(-lines).join(" | ");
}

/**
 * The health check is a protocol of the product's existing verbs. It never
 * inspects the binary: it asks the binary itself.
 */
function health(binary, stage, expectedVersion, timeoutMs) {
  const options = { cwd: stage.workspace, home: stage.home, timeoutMs };

  const version = runChild(binary, ["--version"], options);
  const versionText = version.stdout.trim();
  const versionOk = version.status === 0 && versionText === "siralos " + expectedVersion;
  const versionDetail = versionOk
    ? JSON.stringify(versionText)
    : describeChildFailure(version, null);

  const help = runChild(binary, ["--help"], options);
  const helpOk = help.status === 0 && help.stdout.includes("USAGE:");
  const helpDetail = helpOk
    ? "exit 0 (" + JSON.stringify(firstLine(help.stdout)) + ")"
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
    ? "provider=" +
      record.provider +
      " model=" +
      record.model +
      " answer=" +
      JSON.stringify(record.answer) +
      " failure=null"
    : describeChildFailure(print, record);

  return {
    version: { ok: versionOk, detail: versionDetail },
    help: { ok: helpOk, detail: helpDetail },
    print: { ok: printOk, detail: printDetail, record, stderr: print.stderr, stdout: print.stdout },
    ok: versionOk && helpOk && printOk,
  };
}

function recordHealth(prefix, results) {
  verify(
    prefix + ": --version prints the manifest version",
    results.version.ok,
    results.version.detail,
  );
  verify(prefix + ": --help exits 0 and prints usage", results.help.ok, results.help.detail);
  verify(
    prefix + ": headless --print hello --json returns a non-null answer with null failure",
    results.print.ok,
    results.print.detail,
  );
}

function rootEntries(rootDir, rootName) {
  const base = join(rootDir, rootName);
  const entries = [];
  const visit = (directory) => {
    const children = readdirSync(directory, { withFileTypes: true }).sort((left, right) =>
      left.name.localeCompare(right.name),
    );
    for (const child of children) {
      const full = join(directory, child.name);
      const rel = rootName + "/" + relative(base, full).split(sep).join("/");
      if (child.isDirectory()) {
        entries.push(rel + "\tdir");
        visit(full);
      } else if (child.isFile()) {
        entries.push(rel + "\tfile\t" + statSync(full).size + "\t" + sha256File(full));
      } else {
        entries.push(rel + "\tother");
      }
    }
  };
  if (existsSync(base)) {
    visit(base);
  } else {
    entries.push(rootName + "\tabsent");
  }
  return entries;
}

function treeDigest(rootDir, roots) {
  const entries = roots.flatMap((root) => rootEntries(rootDir, root));
  return { entries, sha256: sha256(Buffer.from(entries.join("\n"), "utf8")) };
}

function threadStoreDigest(home) {
  const root = join(home, ".siralos", "threads");
  if (!existsSync(root)) {
    return { exists: false, entries: [], sha256: sha256(Buffer.from("absent", "utf8")) };
  }
  const entries = rootEntries(join(home, ".siralos"), "threads");
  return { exists: true, entries, sha256: sha256(Buffer.from(entries.join("\n"), "utf8")) };
}

function threadFiles(home) {
  const root = join(home, ".siralos", "threads", "v1");
  if (!existsSync(root)) {
    return [];
  }
  const found = [];
  const visit = (directory) => {
    for (const child of readdirSync(directory, { withFileTypes: true })) {
      const full = join(directory, child.name);
      if (child.isDirectory()) {
        visit(full);
      } else if (child.isFile() && child.name.endsWith(".json") && child.name !== "active.json") {
        found.push(full);
      }
    }
  };
  visit(root);
  return found.sort();
}

function readJson(path) {
  return JSON.parse(readFileSync(path, "utf8"));
}

/**
 * Start a real unscoped --stdio session through the launcher entry and keep
 * its stdin open so it can be the old-image process across activation.
 */
function startStdioSession(entry, stage, label) {
  const child = spawn(entry, ["--stdio"], {
    cwd: stage.workspace,
    env: childEnvironment(stage.home),
    stdio: ["pipe", "pipe", "pipe"],
    windowsHide: true,
  });
  let stdout = "";
  let stderr = "";
  let closed = null;
  child.stdout.setEncoding("utf8");
  child.stderr.setEncoding("utf8");
  child.stdout.on("data", (chunk) => {
    stdout += chunk;
  });
  child.stderr.on("data", (chunk) => {
    stderr += chunk;
  });
  child.on("error", (error) => {
    stderr += "\n[spawn error] " + messageOf(error);
  });
  const closePromise = new Promise((resolvePromise) => {
    child.on("close", (code, signal) => {
      closed = { code, signal };
      resolvePromise(closed);
    });
  });
  child.stdin.on("error", () => {});
  const session = {
    label,
    child,
    get exited() {
      return closed !== null;
    },
    stdout: () => stdout,
    stderr: () => stderr,
    diagnostics: () =>
      "exit=" +
      JSON.stringify(closed) +
      " stdout=" +
      JSON.stringify(stdout.slice(-500)) +
      " stderr=" +
      JSON.stringify(stderr.slice(-500)),
    count: (needle) => stdout.split(needle).length - 1,
    send(text) {
      child.stdin.write(text);
    },
    async waitFor(predicate, timeoutMs) {
      const deadline = Date.now() + timeoutMs;
      for (;;) {
        if (predicate(stdout, stderr)) {
          return true;
        }
        if (closed !== null) {
          return predicate(stdout, stderr);
        }
        if (Date.now() > deadline) {
          return false;
        }
        await sleep(40);
      }
    },
    async exitBy(text, timeoutMs) {
      session.send(text);
      const result = await Promise.race([closePromise, sleep(timeoutMs).then(() => null)]);
      if (result === null) {
        return false;
      }
      return closed !== null;
    },
    async forceKill() {
      if (closed === null) {
        try {
          child.kill();
        } catch {
          // Already gone.
        }
        await Promise.race([closePromise, sleep(5000)]);
      }
    },
  };
  sessions.push(session);
  return session;
}

function makeStageRoot(runRoot) {
  const installation = join(runRoot, "installation");
  const workspace = join(runRoot, "workspace");
  const home = join(runRoot, "home");
  mkdirSync(installation, { recursive: true });
  mkdirSync(workspace, { recursive: true });
  mkdirSync(join(home, ".siralos"), { recursive: true });
  writeFileSync(join(workspace, "siralos.toml"), WORKSPACE_DOCUMENT);
  writeFileSync(join(home, ".siralos", "config.json"), JSON.stringify(USER_CONFIG, null, 2) + "\n");
  return { runRoot, installation, workspace, home };
}

function installationInfo(stage) {
  const selfDir = join(stage.home, ".siralos", "self");
  const root = join(selfDir, "installations");
  if (!existsSync(root)) {
    throw new ProofFailure("no installation root exists under the isolated state");
  }
  const keys = readdirSync(root, { withFileTypes: true })
    .filter((entry) => entry.isDirectory())
    .map((entry) => entry.name)
    .sort();
  if (keys.length !== 1) {
    throw new ProofFailure("expected exactly one installation root, found " + keys.length);
  }
  const key = keys[0];
  const installationRoot = join(root, key);
  return {
    selfDir,
    installationsRoot: root,
    key,
    installationRoot,
    journalPath: join(installationRoot, "journal.json"),
    imagesDir: join(installationRoot, "images"),
  };
}

function readJournalAt(path) {
  const raw = readFileSync(path, "utf8");
  return { raw, json: JSON.parse(raw) };
}

function sameSlot(left, right) {
  return JSON.stringify(left) === JSON.stringify(right);
}

function isHexDigest(value) {
  return typeof value === "string" && /^[0-9a-f]{64}$/u.test(value);
}

function validSlot(slot) {
  return (
    slot !== null &&
    typeof slot === "object" &&
    isHexDigest(slot.digest) &&
    Number.isInteger(slot.bytes) &&
    slot.bytes > 0 &&
    typeof slot.version === "string" &&
    typeof slot.run_id === "string" &&
    slot.run_id.length > 0
  );
}

function journalIsPathFree(raw) {
  return !raw.includes("\\") && !/[A-Za-z]:[\\/]/u.test(raw) && !/installations[\\/]/u.test(raw);
}

function citeExistingTest(relativePath, name) {
  const path = join(REPOSITORY, relativePath);
  const present =
    existsSync(path) && new RegExp("fn\\s+" + name + "\\b", "u").test(readFileSync(path, "utf8"));
  verify(
    "cited existing test (source presence; run by the repository gate): " +
      relativePath +
      " :: " +
      name,
    present,
  );
}

async function runProof() {
  const proofStarted = Date.now();
  if (isInsideRepository(TEMP_PARENT)) {
    throw new HarnessError("the proof temp root resolves inside the repository; refusing");
  }
  mkdirSync(TEMP_PARENT, { recursive: true });
  captureRoot = join(TEMP_PARENT, "captures");
  const version = manifestVersion();
  const head = git(["rev-parse", "HEAD"]);
  const statusBefore = git(["status", "--porcelain", "--untracked-files=all"]);
  const lockDigest = sha256File(join(REPOSITORY, "Cargo.lock"));
  const repoBinaries = [
    join(REPOSITORY, "target", "debug", "siralos.exe"),
    join(REPOSITORY, "target", "debug", "siralos-launcher.exe"),
  ].filter((path) => existsSync(path));
  const repoBinariesBefore = new Map(repoBinaries.map((path) => [path, sha256File(path)]));
  const freeBefore = diskFreeBytes();

  console.log("tree: HEAD " + head);
  console.log("tree: manifest version " + version + ", Cargo.lock sha256 " + lockDigest);
  console.log(
    "repository status before: " + (statusBefore === "" ? "(clean)" : JSON.stringify(statusBefore)),
  );
  console.log("date: " + new Date().toISOString());
  console.log("disk free before: " + (freeBefore === null ? "unknown" : gib(freeBefore)));
  console.log("");

  const runRoot = mkdtempSync(join(TEMP_PARENT, "run-"));
  const stage = makeStageRoot(runRoot);
  const toolsDir = join(runRoot, "tools");
  mkdirSync(toolsDir, { recursive: true });
  console.log("temp root: " + runRoot);

  try {
    // ------------------------------------------------------------------
    // Build the two source binaries into a fresh temp target directory.
    // ------------------------------------------------------------------
    const buildTarget = join(runRoot, "build-target");
    const buildStarted = Date.now();
    const buildResult = spawnCaptured(
      "cargo",
      [
        "build",
        "--locked",
        "--offline",
        "--bin",
        "siralos",
        "--bin",
        "siralos-launcher",
        "--target-dir",
        buildTarget,
        "--config",
        "profile.dev.debug=false",
        "--config",
        "profile.dev.incremental=false",
      ],
      { cwd: REPOSITORY, env: process.env, timeoutMs: BUILD_TIMEOUT_MS },
    );
    const buildElapsed = Date.now() - buildStarted;
    const builtSiralos = join(buildTarget, "debug", "siralos.exe");
    const builtLauncher = join(buildTarget, "debug", "siralos-launcher.exe");
    const buildOutputTail = tailOf(buildResult.stdout + "\n" + buildResult.stderr, 4);
    demand(
      "build: cargo built siralos and siralos-launcher into a fresh temp debug target directory",
      buildResult.status === 0 && existsSync(builtSiralos) && existsSync(builtLauncher),
      buildResult.status === 0
        ? "elapsed " +
            (buildElapsed / 1000).toFixed(1) +
            " s, target " +
            gib(directorySize(buildTarget)) +
            ", " +
            buildOutputTail
        : "cargo exit " + buildResult.status + " after " + buildElapsed + " ms: " + buildOutputTail,
    );
    const builtSiralosDigest = sha256File(builtSiralos);
    const builtLauncherDigest = sha256File(builtLauncher);
    const builtSiralosSize = statSync(builtSiralos).size;
    console.log(
      "build: siralos.exe " +
        statSync(builtSiralos).size +
        " B sha256 " +
        builtSiralosDigest +
        "; siralos-launcher.exe " +
        statSync(builtLauncher).size +
        " B sha256 " +
        builtLauncherDigest,
    );
    verify(
      "build: the two binaries built from this tree are distinct and present",
      statSync(builtSiralos).size > 0 &&
        statSync(builtLauncher).size > 0 &&
        builtSiralosDigest !== builtLauncherDigest,
      "both present",
    );

    // Separate copies: tools/ is the running source with its sibling launcher;
    // installation/siralos.exe is the plain entry being migrated.
    const toolSiralos = join(toolsDir, "siralos.exe");
    const toolLauncher = join(toolsDir, "siralos-launcher.exe");
    const entry = join(stage.installation, "siralos.exe");
    copyFileSync(builtSiralos, toolSiralos);
    copyFileSync(builtLauncher, toolLauncher);
    copyFileSync(builtSiralos, entry);
    verify(
      "stage: the source copy, the plain entry to migrate, the workspace and the isolated home are separate files under the temp root",
      existsSync(toolSiralos) &&
        existsSync(toolLauncher) &&
        existsSync(entry) &&
        entry !== toolSiralos &&
        filesIdentical(entry, builtSiralos) &&
        !isInsideRepository(entry),
      "entry sha256 " + sha256File(entry),
    );

    try {
      rmSync(buildTarget, { recursive: true, force: true, maxRetries: 3, retryDelay: 200 });
      console.log("build: removed temp target cache");
    } catch (error) {
      console.log("build: could not remove temp target cache yet: " + messageOf(error));
    }
    const freeAfterBuild = diskFreeBytes();
    console.log(
      "disk free after build target removal: " +
        (freeAfterBuild === null ? "unknown" : gib(freeAfterBuild)),
    );

    // Pre-create the empty checkpoint-store directory the product creates on
    // the first session (proven by the state control below), so the snapshot
    // measures the health protocol rather than first-run initialization.
    mkdirSync(join(stage.home, ".siralos", "checkpoints"), { recursive: true });

    // ------------------------------------------------------------------
    // State control: a pristine home gains exactly the empty checkpoint dir.
    // ------------------------------------------------------------------
    const controlRoot = join(runRoot, "state-control");
    const controlHome = join(controlRoot, "home");
    mkdirSync(join(controlHome, ".siralos"), { recursive: true });
    writeFileSync(
      join(controlHome, ".siralos", "config.json"),
      JSON.stringify(USER_CONFIG, null, 2) + "\n",
    );
    const controlBefore = treeDigest(controlRoot, ["home"]);
    const controlHealth = health(
      toolSiralos,
      { workspace: stage.workspace, home: controlHome },
      version,
    );
    recordHealth("health (state control on a pristine home)", controlHealth);
    const controlAfter = treeDigest(controlRoot, ["home"]);
    const beforeSet = new Set(controlBefore.entries);
    const afterSet = new Set(controlAfter.entries);
    const added = controlAfter.entries.filter((entry) => !beforeSet.has(entry));
    const removed = controlBefore.entries.filter((entry) => !afterSet.has(entry));
    verify(
      "state control: a pristine home gains exactly the product's empty checkpoint-store directory on its first session",
      removed.length === 0 && added.length === 1 && added[0] === "home/.siralos/checkpoints\tdir",
      "added " + JSON.stringify(added) + ", removed " + JSON.stringify(removed),
    );
    rmSync(controlRoot, { recursive: true, force: true });

    // ------------------------------------------------------------------
    // self install: refuse the running entry, then migrate the copy.
    // ------------------------------------------------------------------
    const homeBeforeRefusal = treeDigest(runRoot, ["home"]).sha256;
    const runningRefusal = runChild(toolSiralos, ["self", "install", "--entry", toolSiralos], {
      cwd: stage.workspace,
      home: stage.home,
    });
    verify(
      "install control: self install refuses its own running entry (SELF_INSTALL_ENTRY_RUNNING)",
      runningRefusal.status === 1 &&
        (runningRefusal.stdout + runningRefusal.stderr).includes("SELF_INSTALL_ENTRY_RUNNING"),
      firstLine(runningRefusal.stdout + runningRefusal.stderr),
    );
    verify(
      "install control: the running-entry refusal wrote no state",
      treeDigest(runRoot, ["home"]).sha256 === homeBeforeRefusal,
      "home digest unchanged",
    );

    const workspaceDigest = treeDigest(runRoot, ["workspace"]).sha256;
    const configDigest = sha256File(join(stage.home, ".siralos", "config.json"));
    const installResult = runChild(toolSiralos, ["self", "install", "--entry", entry], {
      cwd: stage.workspace,
      home: stage.home,
    });
    demand(
      "install: real self install --entry <copy> migrated the copied plain entry",
      installResult.status === 0 && installResult.stdout.includes("self install ok:"),
      installResult.status === 0
        ? firstLine(installResult.stdout)
        : describeChildFailure(installResult, null),
    );
    const installDigestMatch = /image sha256 ([0-9a-f]{64})/u.exec(installResult.stdout);
    verify(
      "install: the generation-1 image is the copied plain siralos.exe bytes (install summary digest matches)",
      installDigestMatch !== null && installDigestMatch[1] === builtSiralosDigest,
      installDigestMatch === null
        ? "no digest in summary"
        : "image digest " + installDigestMatch[1],
    );

    const info = installationInfo(stage);
    const journal = readJournalAt(info.journalPath);
    verify(
      "install: the entry bytes are now the launcher (entry sha256 == siralos-launcher sha256)",
      sha256File(entry) === builtLauncherDigest && !filesIdentical(entry, toolSiralos),
      "entry " + sha256File(entry) + ", launcher " + builtLauncherDigest,
    );
    verify(
      "install: the installation root is keyed under <state>/self/installations/<64 hex>/ with journal.json and images/",
      isHexDigest(info.key) &&
        existsSync(info.journalPath) &&
        existsSync(info.imagesDir) &&
        journal.json.installation_key === info.key,
      "key " + info.key,
    );
    verify(
      "install: the journal is schema 1, kind self-installation-journal, generation 1, rollback null",
      journal.json.schema === 1 &&
        journal.json.kind === "self-installation-journal" &&
        journal.json.generation === 1 &&
        journal.json.rollback === null &&
        validSlot(journal.json.current),
      "generation " + journal.json.generation,
    );
    verify(
      "install: generation-1 current is the old plain siralos.exe digest and byte length with the manifest version",
      journal.json.current.digest === builtSiralosDigest &&
        journal.json.current.bytes === builtSiralosSize &&
        journal.json.current.version === version,
      "digest " + journal.json.current.digest + ", bytes " + journal.json.current.bytes,
    );
    verify(
      "install: the journal is path-free (no drive letter, backslash, or installations path)",
      journalIsPathFree(journal.raw),
      "journal " + Buffer.byteLength(journal.raw) + " B",
    );
    const imagesAfterInstall = readdirSync(info.imagesDir).sort();
    verify(
      "install: images/ holds exactly the content-addressed old image, byte-identical to the plain entry",
      imagesAfterInstall.length === 1 &&
        imagesAfterInstall[0] === builtSiralosDigest + ".exe" &&
        sha256File(join(info.imagesDir, imagesAfterInstall[0])) === builtSiralosDigest,
      imagesAfterInstall.join(", "),
    );
    verify(
      "install: the copied workspace and home config.json are byte-identical after install",
      treeDigest(runRoot, ["workspace"]).sha256 === workspaceDigest &&
        sha256File(join(stage.home, ".siralos", "config.json")) === configDigest,
      "workspace digest " + workspaceDigest,
    );

    // Health through the launcher entry: if this passes, the launcher selected
    // the only image images/ contains, which is the migrated generation-1 current.
    const baselineAfterInstall = treeDigest(runRoot, TREE_ROOTS);
    const installedHealth = health(entry, stage, version);
    recordHealth("health (installed launcher entry, generation 1)", installedHealth);
    verify(
      "install: health through the launcher entry selects the only recorded image (generation-1 current)",
      installedHealth.ok && journal.json.current.digest === builtSiralosDigest,
      "entry sha256 " + sha256File(entry) + " is the launcher",
    );
    const afterInstalledHealth = treeDigest(runRoot, TREE_ROOTS);
    verify(
      "digest: the whole copied installation, workspace and home are entry-for-entry unchanged across the launcher health check",
      afterInstalledHealth.sha256 === baselineAfterInstall.sha256,
      "before " + baselineAfterInstall.sha256 + ", after " + afterInstalledHealth.sha256,
    );
    verify(
      "digest: the isolated home config.json is byte-identical after the health check",
      sha256File(join(stage.home, ".siralos", "config.json")) === configDigest,
      "config sha256 " + configDigest,
    );

    // ------------------------------------------------------------------
    // Real self build candidate stage (isolated state).
    // ------------------------------------------------------------------
    const candidateStage = join(runRoot, "candidate-stage");
    const selfBuildStarted = Date.now();
    const selfBuild = runChild(toolSiralos, ["self", "build", "--stage", candidateStage], {
      cwd: REPOSITORY,
      home: stage.home,
      timeoutMs: BUILD_TIMEOUT_MS,
    });
    const selfBuildElapsed = Date.now() - selfBuildStarted;
    demand(
      "self build: real self build --stage <dir> produced the candidate stage with a receipt (release build)",
      selfBuild.status === 0 && selfBuild.stdout.includes("self build ok:"),
      selfBuild.status === 0
        ? "elapsed " + (selfBuildElapsed / 1000).toFixed(1) + " s; " + firstLine(selfBuild.stdout)
        : "exit " + selfBuild.status + ": " + tailOf(selfBuild.stdout + "\n" + selfBuild.stderr, 5),
    );
    console.log(
      "self build: stage " +
        gib(directorySize(candidateStage)) +
        ", disk free after: " +
        (diskFreeBytes() === null ? "unknown" : gib(diskFreeBytes())),
    );

    const receiptPath = join(candidateStage, "self-build.json");
    const candidatePath = join(candidateStage, "build", "release", "siralos.exe");
    demand(
      "self build: the stage contains self-build.json and build/release/siralos.exe",
      existsSync(receiptPath) && existsSync(candidatePath),
      "receipt " + existsSync(receiptPath) + ", candidate " + existsSync(candidatePath),
    );
    const receipt = readJson(receiptPath);
    const candidateDigest = sha256File(candidatePath);
    const candidateBytes = statSync(candidatePath).size;
    verify(
      "self build: receipt is schema 1 kind self-build status ok with health version/help/headless all true",
      receipt.schema === 1 &&
        receipt.kind === "self-build" &&
        receipt.status === "ok" &&
        receipt.health &&
        receipt.health.version === true &&
        receipt.health.help === true &&
        receipt.health.headless === true,
      "run " + receipt.run_id,
    );
    verify(
      "self build: the receipt candidate digest, byte length and version match the real candidate bytes",
      receipt.candidate_digest === candidateDigest &&
        receipt.candidate_bytes === candidateBytes &&
        receipt.version === version &&
        typeof receipt.run_id === "string" &&
        receipt.run_id.length > 0,
      "digest " + candidateDigest + ", bytes " + candidateBytes,
    );
    verify(
      "self build: the candidate is a distinct image from the installed debug-profile siralos.exe",
      candidateDigest !== builtSiralosDigest,
      candidateDigest + " != " + builtSiralosDigest,
    );
    verify(
      "self build: the candidate is within the 256 MiB artifact bound",
      candidateBytes > 0 && candidateBytes <= 256 * 1024 * 1024,
      candidateBytes + " B",
    );
    verify(
      "self build: the build left the copied workspace and the installation journal untouched",
      treeDigest(runRoot, ["workspace"]).sha256 === workspaceDigest &&
        readFileSync(info.journalPath, "utf8") === journal.raw,
      "workspace digest and journal bytes unchanged",
    );
    const statusAfterSelfBuild = git(["status", "--porcelain", "--untracked-files=all"]);
    verify(
      "repository: self build left git status identical",
      statusAfterSelfBuild === statusBefore,
      statusAfterSelfBuild === ""
        ? "clean"
        : statusAfterSelfBuild === statusBefore
          ? "status unchanged"
          : "before " +
            JSON.stringify(statusBefore) +
            ", after " +
            JSON.stringify(statusAfterSelfBuild),
    );

    // ------------------------------------------------------------------
    // Truncated candidate: refused before any journal change.
    // ------------------------------------------------------------------
    const badStage = join(runRoot, "bad-stage");
    mkdirSync(join(badStage, "build", "release"), { recursive: true });
    copyFileSync(receiptPath, join(badStage, "self-build.json"));
    const candidateDescriptor = openSync(candidatePath, "r");
    const truncated = Buffer.alloc(64 * 1024);
    let readBytes;
    try {
      readBytes = readSync(candidateDescriptor, truncated, 0, truncated.length, 0);
    } finally {
      closeSync(candidateDescriptor);
    }
    writeFileSync(
      join(badStage, "build", "release", "siralos.exe"),
      truncated.subarray(0, readBytes),
    );
    verify(
      "negative control: the truncated candidate is 64 KiB, not a complete binary",
      readBytes === 64 * 1024 &&
        !filesIdentical(join(badStage, "build", "release", "siralos.exe"), candidatePath),
      "sha256 " + sha256File(join(badStage, "build", "release", "siralos.exe")),
    );

    const beforeBadActivation = treeDigest(runRoot, TREE_ROOTS);
    const journalRawBeforeBad = readFileSync(info.journalPath, "utf8");
    const badActivation = runChild(entry, ["self", "activate", "--stage", badStage], {
      cwd: stage.workspace,
      home: stage.home,
    });
    verify(
      "negative control: self activate refuses the truncated candidate with SELF_ACTIVATE_DIGEST_MISMATCH",
      badActivation.status === 1 &&
        (badActivation.stdout + badActivation.stderr).includes("SELF_ACTIVATE_DIGEST_MISMATCH"),
      firstLine(badActivation.stdout + badActivation.stderr),
    );
    verify(
      "negative control: the refused truncated candidate leaves the journal bytes and the whole copied tree exactly unchanged",
      readFileSync(info.journalPath, "utf8") === journalRawBeforeBad &&
        treeDigest(runRoot, TREE_ROOTS).sha256 === beforeBadActivation.sha256,
      "generation " + readJournalAt(info.journalPath).json.generation,
    );
    rmSync(badStage, { recursive: true, force: true });

    // ------------------------------------------------------------------
    // Conversation before the update: an unscoped --stdio session saves a
    // thread, then stays alive as the old image across activation.
    // ------------------------------------------------------------------
    verify(
      "threads: no thread store exists before the first unscoped interactive session",
      !existsSync(join(stage.home, ".siralos", "threads")),
      "thread store absent",
    );
    const sessionA = startStdioSession(entry, stage, "before-update");
    const aPrompted = await sessionA.waitFor((out) => out.includes("> "), SESSION_TIMEOUT_MS);
    demand(
      "conversation: the old image's unscoped --stdio session starts and prompts",
      aPrompted,
      sessionA.diagnostics(),
    );
    sessionA.send("hello\n");
    const aAnswered = await sessionA.waitFor(
      (out) => out.includes("Siralos received: hello") && out.split("> ").length - 1 >= 2,
      SESSION_TIMEOUT_MS,
    );
    demand(
      "conversation: the old image answers the first unscoped turn and settles (fake provider, no network)",
      aAnswered,
      sessionA.diagnostics(),
    );
    let threadJsonFiles = threadFiles(stage.home);
    let threadPath = threadJsonFiles.length === 1 ? threadJsonFiles[0] : null;
    let threadDocument = threadPath === null ? null : readJson(threadPath);
    verify(
      "threads: the settled unscoped turn wrote one active conversation thread under state/threads/v1",
      threadJsonFiles.length === 1 &&
        threadDocument !== null &&
        threadDocument.items.length === 2 &&
        threadDocument.items[0].type === "user_message" &&
        threadDocument.items[0].content === "hello" &&
        threadDocument.items[1].type === "assistant_message" &&
        threadDocument.items[1].content.includes("Siralos received: hello"),
      threadPath === null
        ? "no thread file"
        : relative(stage.home, threadPath).split(sep).join("/"),
    );
    const threadIdBefore = threadDocument === null ? null : threadDocument.thread_id;
    const threadBytesBeforeActivation = threadPath === null ? null : sha256File(threadPath);
    verify(
      "conversation: the old-image --stdio process is still alive before activation (stdin held open)",
      !sessionA.exited,
      "pid " + sessionA.child.pid,
    );

    // ------------------------------------------------------------------
    // Activation while the old image process is running.
    // ------------------------------------------------------------------
    const journalBeforeActivation = readJournalAt(info.journalPath);
    const oldSlot = journalBeforeActivation.json.current;
    const activation = runChild(entry, ["self", "activate", "--stage", candidateStage], {
      cwd: stage.workspace,
      home: stage.home,
      timeoutMs: 10 * 60 * 1000,
    });
    demand(
      "activation: real self activate --stage through the launcher entry (no --installation) succeeded",
      activation.status === 0 && activation.stdout.includes("self activate ok:"),
      activation.status === 0
        ? firstLine(activation.stdout)
        : "exit " +
            activation.status +
            ": " +
            tailOf(activation.stdout + "\n" + activation.stderr, 5),
    );
    const journalAfterActivation = readJournalAt(info.journalPath);
    verify(
      "activation: the journal generation advanced by exactly 1, current = candidate digest, rollback = old current",
      journalAfterActivation.json.generation === journalBeforeActivation.json.generation + 1 &&
        journalAfterActivation.json.current.digest === candidateDigest &&
        journalAfterActivation.json.current.bytes === candidateBytes &&
        journalAfterActivation.json.current.version === version &&
        sameSlot(journalAfterActivation.json.rollback, oldSlot),
      "generation " +
        journalAfterActivation.json.generation +
        ", current " +
        journalAfterActivation.json.current.digest,
    );
    verify(
      "activation: the launcher entry bytes are unchanged (activation never replaces the entry)",
      sha256File(entry) === builtLauncherDigest,
      "entry sha256 " + sha256File(entry),
    );
    verify(
      "activation: the activation summary reports the candidate digest and the previous (old current) digest",
      activation.stdout.includes(candidateDigest) && activation.stdout.includes(builtSiralosDigest),
      "summary names candidate and previous digest",
    );
    verify(
      "activation: both content-addressed images exist and hash to their recorded digests",
      sha256File(join(info.imagesDir, candidateDigest + ".exe")) === candidateDigest &&
        sha256File(join(info.imagesDir, oldSlot.digest + ".exe")) === oldSlot.digest,
      candidateDigest.slice(0, 12) + " and " + oldSlot.digest.slice(0, 12),
    );
    verify(
      "activation: the copied workspace is byte-identical after activation",
      treeDigest(runRoot, ["workspace"]).sha256 === workspaceDigest,
      "workspace digest " + workspaceDigest,
    );
    verify(
      "activation: the conversation thread bytes are unchanged by activation",
      threadPath !== null && sha256File(threadPath) === threadBytesBeforeActivation,
      "thread sha256 " + threadBytesBeforeActivation,
    );
    await sleep(300);
    verify(
      "activation: the old-image --stdio process is still alive after the journal committed the new image",
      !sessionA.exited,
      "pid " + sessionA.child.pid,
    );

    // Prove the launcher selects the new current image: move the rollback
    // image out of images/ temporarily; a successful launch can then only be
    // the candidate.
    const oldImagePath = join(info.imagesDir, oldSlot.digest + ".exe");
    const oldImageAside = join(runRoot, "old-image.aside");
    renameSync(oldImagePath, oldImageAside);
    let selectedNewOk = false;
    let selectedNewDetail = "";
    try {
      const versionRun = runChild(entry, ["--version"], { cwd: stage.workspace, home: stage.home });
      const printRun = runChild(entry, ["--cwd", stage.workspace, "--print", "hello", "--json"], {
        cwd: stage.workspace,
        home: stage.home,
      });
      let record = null;
      try {
        record = JSON.parse(printRun.stdout);
      } catch {
        record = null;
      }
      selectedNewOk =
        versionRun.status === 0 &&
        versionRun.stdout.trim() === "siralos " + version &&
        printRun.status === 0 &&
        record !== null &&
        record.failure === null &&
        typeof record.answer === "string" &&
        record.answer.length > 0;
      selectedNewDetail = selectedNewOk
        ? "with images/<old>.exe moved aside, the launcher ran the candidate and answered"
        : describeChildFailure(printRun, record);
    } finally {
      renameSync(oldImageAside, oldImagePath);
    }
    verify(
      "activation: launch through the launcher selects the new candidate (with the old rollback image moved aside, version and headless print still succeed)",
      selectedNewOk && sha256File(oldImagePath) === oldSlot.digest,
      selectedNewDetail,
    );

    // Non-zero child exit never rolls back.
    const journalBeforeNonZero = readFileSync(info.journalPath, "utf8");
    const nonZero = runChild(entry, ["--definitely-not-a-siralos-option"], {
      cwd: stage.workspace,
      home: stage.home,
    });
    verify(
      "launcher: a non-zero child exit is propagated and never triggers a rollback (journal bytes unchanged)",
      nonZero.status !== 0 &&
        !nonZero.stdout.includes("automatic rollback") &&
        readFileSync(info.journalPath, "utf8") === journalBeforeNonZero,
      "child exit " +
        nonZero.status +
        ", generation " +
        readJournalAt(info.journalPath).json.generation,
    );

    const activatedHealth = health(entry, stage, version);
    recordHealth("health (activated launcher entry, generation 2)", activatedHealth);
    verify(
      "health: the post-activation headless stdout is a clean single JSON record (no rollback notice on stdout)",
      activatedHealth.print.ok && !activatedHealth.print.stdout.includes("automatic rollback"),
      "stdout parses as one JSON record",
    );

    // Close the old --stdio session cleanly (releasing its thread claim).
    const aExited = await sessionA.exitBy("/exit\n", SESSION_TIMEOUT_MS);
    demand(
      "conversation: the old-image --stdio session exits cleanly on /exit after the update",
      aExited && sessionA.child.exitCode === 0,
      sessionA.diagnostics(),
    );
    verify(
      "threads: the old-image session released its claim after exit and the thread file remains",
      threadFiles(stage.home).includes(threadPath) &&
        !existsSync(threadPath.replace(/\.json$/u, ".claim")),
      "thread file kept; claim removed",
    );

    // Headless --print never reads or saves threads.
    const threadDigestBeforeHeadless = threadStoreDigest(stage.home).sha256;
    const headlessExclusion = runChild(
      entry,
      ["--cwd", stage.workspace, "--print", "hello", "--json"],
      { cwd: stage.workspace, home: stage.home },
    );
    let headlessRecord = null;
    try {
      headlessRecord = JSON.parse(headlessExclusion.stdout);
    } catch {
      headlessRecord = null;
    }
    verify(
      "threads: headless --print does not read or save the thread store (byte-identical thread tree, valid JSON)",
      headlessExclusion.status === 0 &&
        headlessRecord !== null &&
        headlessRecord.failure === null &&
        typeof headlessRecord.answer === "string" &&
        headlessRecord.answer.length > 0 &&
        threadStoreDigest(stage.home).sha256 === threadDigestBeforeHeadless,
      "headless exit " +
        headlessExclusion.status +
        ", thread tree sha256 " +
        threadDigestBeforeHeadless,
    );

    // New process through the launcher auto-resumes the saved conversation.
    const sessionB = startStdioSession(entry, stage, "after-update");
    const bRestored = await sessionB.waitFor(
      (out) => out.includes("You: hello") && out.includes("> "),
      SESSION_TIMEOUT_MS,
    );
    demand(
      "conversation: a new unscoped --stdio process on the updated build auto-restores the old thread's transcript (You: hello)",
      bRestored,
      sessionB.diagnostics(),
    );
    sessionB.send("second\n");
    sessionB.send("/exit\n");
    await sessionB.waitFor(() => sessionB.exited, SESSION_TIMEOUT_MS);
    await sleep(100);
    verify(
      "conversation: the resumed process continues the conversation and exits 0 (answer to the second prompt)",
      sessionB.child.exitCode === 0 && sessionB.stdout().includes("Siralos received: second"),
      sessionB.diagnostics(),
    );
    threadJsonFiles = threadFiles(stage.home);
    const threadAfter = threadJsonFiles.length === 1 ? readJson(threadJsonFiles[0]) : null;
    verify(
      "threads: auto-resume kept the same thread id and grew its history to four items (hello, answer, second, answer)",
      threadAfter !== null &&
        threadAfter.thread_id === threadIdBefore &&
        threadAfter.items.length === 4 &&
        threadAfter.items[0].content === "hello" &&
        threadAfter.items[3].type === "assistant_message" &&
        threadAfter.items[3].content.includes("Siralos received: second"),
      threadAfter === null
        ? "no thread file"
        : "thread " + threadAfter.thread_id + ", items " + threadAfter.items.length,
    );
    verify(
      "threads: the active thread file is the same file across the update and the resumed process released its claim",
      threadJsonFiles.length === 1 &&
        threadJsonFiles[0] === threadPath &&
        !existsSync(threadPath.replace(/\.json$/u, ".claim")),
      relative(stage.home, threadPath).split(sep).join("/"),
    );

    // ------------------------------------------------------------------
    // Explicit launcher self rollback: generation + 1 back to the old image.
    // ------------------------------------------------------------------
    const threadBytesBeforeRollback = sha256File(threadPath);
    const beforeRollback = readJournalAt(info.journalPath);
    const rollback = runChild(entry, ["self", "rollback"], {
      cwd: stage.workspace,
      home: stage.home,
    });
    demand(
      "explicit rollback: the launcher's exact self rollback command succeeded",
      rollback.status === 0 && rollback.stdout.includes("self rollback ok"),
      rollback.status === 0
        ? firstLine(rollback.stdout)
        : firstLine(rollback.stdout + rollback.stderr),
    );
    const journalAfterRollback = readJournalAt(info.journalPath);
    verify(
      "explicit rollback: generation + 1, current = the old current slot, rollback = null",
      journalAfterRollback.json.generation === beforeRollback.json.generation + 1 &&
        sameSlot(journalAfterRollback.json.current, oldSlot) &&
        journalAfterRollback.json.rollback === null,
      "generation " +
        journalAfterRollback.json.generation +
        ", current " +
        journalAfterRollback.json.current.digest,
    );
    verify(
      "explicit rollback: the entry bytes are unchanged and the restored image is the old image bytes",
      sha256File(entry) === builtLauncherDigest &&
        sha256File(join(info.imagesDir, oldSlot.digest + ".exe")) === oldSlot.digest,
      "entry sha256 " + sha256File(entry),
    );
    verify(
      "explicit rollback: the conversation thread file is byte-identical after rollback",
      threadPath !== null && sha256File(threadPath) === threadBytesBeforeRollback,
      "thread sha256 " + threadBytesBeforeRollback,
    );
    const rolledBackHealth = health(entry, stage, version);
    recordHealth("health (explicitly rolled-back launcher entry, generation 3)", rolledBackHealth);
    verify(
      "explicit rollback: the restored image runs through the launcher entry and the workspace is unchanged",
      rolledBackHealth.ok && treeDigest(runRoot, ["workspace"]).sha256 === workspaceDigest,
      "workspace digest " + workspaceDigest,
    );

    // ------------------------------------------------------------------
    // Re-activate the candidate, then corrupt the current image to trigger
    // the narrow automatic rollback.
    // ------------------------------------------------------------------
    const reactivate = runChild(entry, ["self", "activate", "--stage", candidateStage], {
      cwd: stage.workspace,
      home: stage.home,
      timeoutMs: 10 * 60 * 1000,
    });
    demand(
      "re-activation: the candidate stage activates again over the rolled-back old image",
      reactivate.status === 0 && reactivate.stdout.includes("self activate ok:"),
      reactivate.status === 0
        ? firstLine(reactivate.stdout)
        : firstLine(reactivate.stdout + reactivate.stderr),
    );
    const journalBeforeCorruption = readJournalAt(info.journalPath);
    verify(
      "re-activation: generation + 1, current = candidate, rollback = old current again",
      journalBeforeCorruption.json.generation === journalAfterRollback.json.generation + 1 &&
        journalBeforeCorruption.json.current.digest === candidateDigest &&
        sameSlot(journalBeforeCorruption.json.rollback, oldSlot),
      "generation " + journalBeforeCorruption.json.generation,
    );

    const candidateImagePath = join(info.imagesDir, candidateDigest + ".exe");
    truncateSync(candidateImagePath, 4096);
    verify(
      "auto rollback trigger: the current image is corrupted in place (4096 bytes, hash no longer the recorded digest)",
      sha256File(candidateImagePath) !== candidateDigest &&
        statSync(candidateImagePath).size === 4096,
      "now " + statSync(candidateImagePath).size + " B",
    );
    const autoRollback = runChild(entry, ["--cwd", stage.workspace, "--print", "hello", "--json"], {
      cwd: stage.workspace,
      home: stage.home,
    });
    let autoRecord = null;
    try {
      autoRecord = JSON.parse(autoRollback.stdout);
    } catch {
      autoRecord = null;
    }
    const expectedNotice =
      "siralos: automatic rollback: restored version " +
      version +
      " (sha256 " +
      oldSlot.digest +
      ") because the current image could not be started";
    demand(
      "automatic rollback: a corrupt current image makes the launcher commit the rollback and spawn the restored image",
      autoRollback.status === 0 &&
        autoRecord !== null &&
        autoRecord.failure === null &&
        typeof autoRecord.answer === "string" &&
        autoRecord.answer.length > 0,
      describeChildFailure(autoRollback, autoRecord),
    );
    verify(
      "automatic rollback: the success notice is the exact path-free stderr line and never stdout",
      autoRollback.stderr.trim() === expectedNotice &&
        !autoRollback.stdout.includes("automatic rollback") &&
        !autoRollback.stderr.includes(runRoot) &&
        !/[A-Za-z]:[\\/]/u.test(autoRollback.stderr) &&
        !autoRollback.stderr.includes(stage.home) &&
        !autoRollback.stderr.includes(stage.workspace),
      JSON.stringify(autoRollback.stderr.trim()),
    );
    verify(
      "automatic rollback: the --print-style child's stdout is one clean JSON record (parses; no notice text)",
      autoRecord !== null && !autoRollback.stdout.includes("automatic rollback"),
      "answer " + JSON.stringify(autoRecord === null ? null : autoRecord.answer),
    );
    const journalAfterAutoRollback = readJournalAt(info.journalPath);
    verify(
      "automatic rollback: exactly one journal CAS: generation + 1, current = old slot, rollback = null",
      journalAfterAutoRollback.json.generation === journalBeforeCorruption.json.generation + 1 &&
        sameSlot(journalAfterAutoRollback.json.current, oldSlot) &&
        journalAfterAutoRollback.json.rollback === null,
      "generation " +
        journalAfterAutoRollback.json.generation +
        ", current " +
        journalAfterAutoRollback.json.current.digest,
    );
    const afterAutoRollbackRaw = readFileSync(info.journalPath, "utf8");
    const afterAutoRollbackVersion = runChild(entry, ["--version"], {
      cwd: stage.workspace,
      home: stage.home,
    });
    verify(
      "automatic rollback: the restored image is the old image at its content-addressed path and it runs (version + JSON answer)",
      sha256File(join(info.imagesDir, oldSlot.digest + ".exe")) === oldSlot.digest &&
        autoRecord !== null &&
        autoRecord.failure === null &&
        afterAutoRollbackVersion.status === 0 &&
        afterAutoRollbackVersion.stdout.trim() === "siralos " + version,
      "digest " +
        oldSlot.digest +
        ", --version " +
        JSON.stringify(afterAutoRollbackVersion.stdout.trim()),
    );
    verify(
      "automatic rollback: a following launch is stable (no repeat rollback; journal bytes unchanged, exit 0)",
      afterAutoRollbackVersion.status === 0 &&
        readFileSync(info.journalPath, "utf8") === afterAutoRollbackRaw &&
        !afterAutoRollbackVersion.stderr.includes("automatic rollback"),
      "generation " + readJournalAt(info.journalPath).json.generation,
    );

    // ------------------------------------------------------------------
    // Cited existing evidence: this proof does not re-run these cargo
    // tests. They are part of the repository gate and cover kill points,
    // thread exclusions, and /self-rebuild relaunch semantics.
    // ------------------------------------------------------------------
    console.log("");
    console.log(
      "Cited existing test evidence (source presence checked here; run by npm run check):",
    );
    citeExistingTest(
      "crates/siralos-adapters/src/self_activate/pointer_tests.rs",
      "journal_kill_points_leave_a_complete_old_or_new_journal",
    );
    citeExistingTest(
      "crates/siralos-adapters/src/self_activate/launch_tests.rs",
      "kill_points_around_the_auto_rollback_commit_leave_a_complete_journal",
    );
    citeExistingTest(
      "crates/siralos-adapters/src/self_activate/pointer_tests.rs",
      "install_completes_a_launcher_journal_and_refuses_unsafe_entries",
    );
    citeExistingTest(
      "crates/siralos-adapters/src/self_activate/pointer_tests.rs",
      "install_migrates_a_legacy_entry_creates_the_journal_and_collects_images",
    );
    citeExistingTest(
      "crates/siralos-cli/tests/launcher.rs",
      "killed_processes_at_journal_points_leave_a_complete_old_or_new_journal",
    );
    citeExistingTest(
      "crates/siralos-cli/tests/launcher.rs",
      "killed_processes_at_auto_rollback_journal_points_leave_complete_old_or_new_journal",
    );
    citeExistingTest(
      "crates/siralos-cli/tests/launcher.rs",
      "real_temp_installation_survives_activation_while_old_image_runs_and_rolls_back",
    );
    citeExistingTest(
      "crates/siralos-cli/src/interactive/thread_tests.rs",
      "auto_resume_sends_prior_typed_history_with_fresh_system_tools_and_policy",
    );
    citeExistingTest(
      "crates/siralos-cli/src/interactive/thread_tests.rs",
      "stdio_loop_saves_resumes_and_new_switches_the_active_thread",
    );
    citeExistingTest(
      "crates/siralos-cli/src/interactive/thread_tests.rs",
      "headless_never_reads_or_saves_threads",
    );
    citeExistingTest(
      "crates/siralos-cli/src/interactive/thread_tests.rs",
      "scoped_session_never_loads_or_saves_threads",
    );
    citeExistingTest(
      "crates/siralos-cli/src/interactive/thread_tests.rs",
      "self_rebuild_flush_saves_the_thread_and_the_dropped_session_releases_its_claim",
    );
    citeExistingTest(
      "crates/siralos-cli/src/interactive/self_rebuild.rs",
      "a_passing_build_on_a_launcher_owned_image_opens_the_new_image",
    );
    citeExistingTest(
      "crates/siralos-cli/src/interactive/self_rebuild.rs",
      "a_refused_activation_never_claims_the_new_build_and_opens_the_last_generation",
    );
    citeExistingTest(
      "crates/siralos-cli/src/interactive/self_rebuild.rs",
      "a_failed_legacy_activation_reopens_the_run_tied_rollback_image_not_the_candidate",
    );
    citeExistingTest(
      "crates/siralos-cli/src/interactive/self_rebuild.rs",
      "the_tui_loop_flushes_joins_restores_and_then_returns_the_relaunch",
    );
    citeExistingTest(
      "crates/siralos-cli/tests/self_rebuild.rs",
      "relaunch_forwards_arguments_environment_and_all_three_stdio_streams",
    );
    citeExistingTest(
      "crates/siralos-cli/tests/self_rebuild.rs",
      "host_backend_launcher_success_commits_generation_plus_one_and_opens_the_new_image",
    );

    // ------------------------------------------------------------------
    // Final invariants.
    // ------------------------------------------------------------------
    const statusAfter = git(["status", "--porcelain", "--untracked-files=all"]);
    verify(
      "repository: the proof left git status identical (it wrote only under the temp directory)",
      statusAfter === statusBefore,
      statusAfter === statusBefore
        ? statusAfter === ""
          ? "status unchanged (clean)"
          : "status unchanged (" + JSON.stringify(statusAfter) + ")"
        : "before " + JSON.stringify(statusBefore) + ", after " + JSON.stringify(statusAfter),
    );
    verify(
      "repository: Cargo.lock and every pre-existing repo target binary hash are unchanged",
      sha256File(join(REPOSITORY, "Cargo.lock")) === lockDigest &&
        repoBinaries.every(
          (path) => existsSync(path) && sha256File(path) === repoBinariesBefore.get(path),
        ),
      repoBinaries.length === 0
        ? "no repo target binaries were present to protect"
        : repoBinaries.map((path) => relative(REPOSITORY, path).split(sep).join("/")).join(", ") +
            " unchanged",
    );
    verify(
      "digest: the copied workspace is byte-identical from the first install snapshot to the end of the proof",
      treeDigest(runRoot, ["workspace"]).sha256 === workspaceDigest,
      "workspace digest " + workspaceDigest,
    );
    verify(
      "digest: the isolated home config.json is byte-identical to its staged bytes at the end of the proof",
      sha256File(join(stage.home, ".siralos", "config.json")) === configDigest,
      "config sha256 " + configDigest,
    );

    console.log("");
    console.log("Summary — product protocol vs harness decision:");
    console.log(
      "  Product protocol: real self install (launcher migration, journal schema 1 generation 1), real self build",
    );
    console.log(
      "    candidate receipt, real self activate --stage (journal generation +1, current=candidate, rollback=old),",
    );
    console.log(
      "    launcher self rollback, automatic launcher rollback on a corrupt current image (one CAS, path-free",
    );
    console.log(
      "    stderr notice, clean stdout), the existing --version/--help/--print verbs, and unscoped --stdio",
    );
    console.log(
      "    conversation threads that auto-resume across the update; headless --print ignores them.",
    );
    console.log(
      "  Harness decision: the temp layout and source copies, the temporary debug-profile build (debug off,",
    );
    console.log(
      "    incremental off), every digest/byte snapshot, the truncated-candidate control, keeping the old --stdio",
    );
    console.log(
      "    process alive across activation, moving the old image aside to prove selection, corrupting the current",
    );
    console.log("    image to trigger the narrow rollback, and the citation-only test list.");
    console.log("");

    const elapsed = Date.now() - proofStarted;
    const freeEnd = diskFreeBytes();
    console.log(
      "proof:installation-update " +
        (failures.length === 0 ? "PASS" : "FAIL") +
        " — " +
        passed +
        " assertions passed, " +
        failures.length +
        " failed; HEAD " +
        head +
        "; duration " +
        (elapsed / 1000).toFixed(1) +
        " s; date " +
        new Date().toISOString(),
    );
    console.log(
      "proof:installation-update resources — build " +
        (buildElapsed / 1000).toFixed(1) +
        " s, self build " +
        (selfBuildElapsed / 1000).toFixed(1) +
        " s, disk free " +
        (freeBefore === null ? "unknown" : gib(freeBefore)) +
        " -> " +
        (freeEnd === null ? "unknown" : gib(freeEnd)) +
        "; run root removed=" +
        !KEEP,
    );
    if (failures.length > 0) {
      console.log("failed assertions: " + failures.join("; "));
      throw new ProofFailure("assertions failed");
    }
    return elapsed;
  } finally {
    for (const session of sessions) {
      await session.forceKill();
    }
    if (KEEP) {
      console.log("stage kept: " + runRoot);
    } else {
      try {
        rmSync(runRoot, { recursive: true, force: true, maxRetries: 5, retryDelay: 250 });
        rmSync(captureRoot, { recursive: true, force: true });
        try {
          if (readdirSync(TEMP_PARENT).length === 0) {
            rmSync(TEMP_PARENT, { recursive: true, force: true });
          }
        } catch {
          // Leaving an empty parent directory is harmless.
        }
      } catch (error) {
        console.log("cleanup: could not fully remove temp root: " + messageOf(error));
      }
    }
  }
}

let exitCode = 0;
try {
  await runProof();
} catch (error) {
  if (error instanceof ProofFailure) {
    exitCode = 1;
    console.log(
      "proof:installation-update FAIL — " +
        passed +
        " assertions passed, " +
        failures.length +
        " failed: " +
        messageOf(error),
    );
  } else if (error instanceof HarnessError) {
    exitCode = 2;
    console.log("proof:installation-update HARNESS ERROR — " + messageOf(error));
  } else {
    exitCode = 2;
    console.log(
      "proof:installation-update HARNESS ERROR — unexpected: " +
        (error && error.stack ? error.stack : messageOf(error)),
    );
  }
}
process.exit(exitCode);
