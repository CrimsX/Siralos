/**
 * Deterministic completeness check for the public development bootstrap.
 *
 * This gate checks only stable bootstrap facts: the header's static metadata,
 * the pointer to ROADMAP.md as the single canonical status source, section
 * order, the AGENTS.md bootstrap link, and the stable requirement registers.
 * It does not validate milestone status or verified commits: those are volatile
 * and live only in ROADMAP.md.
 */
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { pathToFileURL } from "node:url";

const CONTEXT_SECTIONS = [
  "## 1. Product definition",
  "## 2. Current implementation reality",
  "## 3. Current roadmap position",
  "## 4. Stage 3R migration track",
  "## 5. Rust engineering direction",
  "## 6. Architecture",
  "## 7. Permanent security model",
  "## 8. Mutation model",
  "## 9. Context model",
  "## 10. Provider model",
  "## 11. Godot domain policy",
  "## 12. Domain host boundary",
  "## 13. R2 differential contract",
  "## 14. H1 / H2 / ICM / H3",
  "## 15. Stage 4 direction",
  "## 16. Stage 5 / 6 guardrails (lean vision, ADR 0036)",
  "## 17. Harness-derived design lessons",
  "## 18. Anti-patterns",
  "## 19. Verification model",
  "## 20. Authoritative documentation index",
  "## 21. Prompt / goal generation rules",
  "## 22. New-session bootstrap",
];

const REQUIRED_METADATA = new Map([
  ["Project", "Siralos"],
  ["Context schema", "1"],
  ["Status", "Active development"],
  ["Public stages", "6"],
  ["Migration track", "Stage 3R"],
  ["Milestone status", "see ../../ROADMAP.md — the single canonical status source."],
  ["Canonical repository", "https://github.com/CrimsX/Siralos"],
]);

/** Fields that used to duplicate volatile status and must not come back. */
const VOLATILE_METADATA = new Set([
  "Current completed milestone",
  "Next milestone",
  "Last verified commit",
  "Latest verified executable worktree",
]);

function expectedIds(prefix, count, width) {
  return Array.from(
    { length: count },
    (_, index) => `${prefix}-${String(index + 1).padStart(width, "0")}`,
  );
}

const REGISTER_EXPECTATIONS = [
  { key: "core", pattern: /^\|\s*(CORE-\d{3})\s*\|/gm, ids: expectedIds("CORE", 20, 3) },
  { key: "harness", pattern: /^\|\s*(HAR-\d{3})\s*\|/gm, ids: expectedIds("HAR", 56, 3) },
  { key: "anti-pattern", pattern: /^\|\s*(AP-\d{3})\s*\|/gm, ids: expectedIds("AP", 17, 3) },
  { key: "RFC", pattern: /^\|\s*(RFC-\d{4})\s*\|/gm, ids: expectedIds("RFC", 20, 4) },
  { key: "golden trace", pattern: /^\|\s*(GT-\d{3})\s*\|/gm, ids: expectedIds("GT", 19, 3) },
];

/** The leading fenced `text` metadata block of the context document. */
function headerBlock(context) {
  const match =
    /^# Siralos project context\r?\n\r?\n```text\r?\n([\s\S]*?)\r?\n```(?:\r?\n|$)/.exec(context);
  return match === null ? null : match[1];
}

function parseMetadata(context) {
  const metadata = new Map();
  const violations = [];
  const block = headerBlock(context);
  if (block === null) {
    violations.push("project context must open with a fenced `text` metadata block");
    return { metadata, violations };
  }
  for (const line of block.split(/\r?\n/)) {
    if (line.trim() === "") {
      continue;
    }
    const match = /^([^:]+):\s*(.*)$/.exec(line);
    if (match === null) {
      violations.push(`unparsed header metadata line: ${line}`);
      continue;
    }
    const key = match[1].trim();
    const value = match[2].trim();
    if (metadata.has(key)) {
      violations.push(`duplicate header metadata key: ${key}`);
    }
    metadata.set(key, value);
  }
  return { metadata, violations };
}

function collectIds(text, pattern) {
  pattern.lastIndex = 0;
  return [...text.matchAll(pattern)].map((match) => match[1]);
}

/** Validate public context and registry content without filesystem effects. */
export function validateProjectContext(input) {
  const violations = [];
  const { metadata, violations: metadataViolations } = parseMetadata(input.context);
  violations.push(...metadataViolations);

  for (const [key, expected] of REQUIRED_METADATA) {
    if (metadata.get(key) !== expected) {
      violations.push(`metadata ${key} must equal ${expected}`);
    }
  }

  for (const key of metadata.keys()) {
    if (REQUIRED_METADATA.has(key)) {
      continue;
    }
    if (VOLATILE_METADATA.has(key)) {
      violations.push(
        `volatile metadata ${key} must not be restated; milestone status lives only in ROADMAP.md`,
      );
    } else {
      violations.push(`unexpected header metadata field: ${key}`);
    }
  }

  if (!input.context.includes("[ROADMAP.md](../../ROADMAP.md)")) {
    violations.push("project context must link to ROADMAP.md as the canonical status source");
  }

  const lines = input.context.split(/\r?\n/);
  const knownSections = new Set(CONTEXT_SECTIONS);
  for (const line of lines) {
    if (line.startsWith("## ") && !knownSections.has(line)) {
      violations.push(`unexpected context section: ${line}`);
    }
  }

  let previous = -1;
  for (const section of CONTEXT_SECTIONS) {
    const first = lines.indexOf(section);
    if (first < 0) {
      violations.push(`missing context section: ${section}`);
      continue;
    }
    if (lines.lastIndexOf(section) !== first) {
      violations.push(`context section appears more than once: ${section}`);
    }
    if (first <= previous) {
      violations.push(`context section is out of order: ${section}`);
    }
    previous = Math.max(previous, first);
  }

  if (!input.agents.includes("docs/development/PROJECT_CONTEXT.md")) {
    violations.push("AGENTS.md does not bootstrap PROJECT_CONTEXT.md");
  }

  const sources = {
    core: input.requirements,
    harness: input.requirements,
    "anti-pattern": input.requirements,
    RFC: input.rfc,
    "golden trace": input.golden,
  };
  for (const expectation of REGISTER_EXPECTATIONS) {
    const actual = collectIds(sources[expectation.key], expectation.pattern);
    if (JSON.stringify(actual) !== JSON.stringify(expectation.ids)) {
      violations.push(`${expectation.key} registry must contain its exact ordered ID range once`);
    }
  }

  return violations;
}

export function runCheck(root) {
  const read = (path) => readFileSync(join(root, path), "utf8");
  return validateProjectContext({
    context: read("docs/development/PROJECT_CONTEXT.md"),
    agents: read("AGENTS.md"),
    requirements: read("docs/requirements/REQUIREMENTS.md"),
    rfc: read("docs/architecture/RFC_INDEX.md"),
    golden: read("docs/development/GOLDEN_TRACES.md"),
  });
}

function main() {
  const root = join(import.meta.dirname, "..");
  let violations;
  try {
    violations = runCheck(root);
  } catch {
    console.error("Project-context check could not read its authoritative inputs.");
    process.exit(1);
  }
  if (violations.length > 0) {
    console.error("Project-context violations:");
    for (const violation of violations) {
      console.error(`  - ${violation}`);
    }
    process.exit(1);
  }
  console.log(
    "Project-context check passed: stable bootstrap metadata, section order, ROADMAP pointer, and registries are complete.",
  );
}

if (import.meta.url === pathToFileURL(process.argv[1]).href) {
  main();
}
