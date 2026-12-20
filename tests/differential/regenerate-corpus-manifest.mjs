// Regenerate the R3 corpus manifest digests (canonical form).
// Usage: node tests/differential/regenerate-corpus-manifest.mjs
import { readFileSync, readdirSync, writeFileSync } from "node:fs";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { canonicalizeJson, sha256Hex } from "./shared/canonical.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const CORPUS = join(HERE, "corpus");

const manifest = JSON.parse(readFileSync(join(CORPUS, "manifest.json"), "utf8"));
const entries = [];
for (const name of readdirSync(CORPUS).filter(
  (name) => name.endsWith(".json") && name !== "manifest.json",
)) {
  const text = readFileSync(join(CORPUS, name), "utf8");
  const scenario = JSON.parse(text);
  entries.push({ file: name, sha256: sha256Hex(canonicalizeJson(scenario)) });
}
// Plain code-unit order (ASCII file names, so identical to code-point and
// UTF-8 byte order), matching the manifest/loader ordering; localeCompare is
// locale-sensitive.
entries.sort((a, b) => (a.file < b.file ? -1 : a.file > b.file ? 1 : 0));
manifest.scenarios = entries;
manifest.corpusSha256 = sha256Hex(
  canonicalizeJson({
    schemaVersion: manifest.schemaVersion,
    corpusVersion: manifest.corpusVersion,
    scenarios: manifest.scenarios,
  }),
);
writeFileSync(join(CORPUS, "manifest.json"), JSON.stringify(manifest, null, 2) + "\n", "utf8");
console.log("manifest regenerated:", manifest.corpusSha256);
