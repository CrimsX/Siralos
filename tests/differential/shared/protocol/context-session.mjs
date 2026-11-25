/**
 * Context projection, TUI render, and session-replay record validation.
 */
import { canonicalizeJson } from "../canonical.mjs";
import { CONTRACT_LIMITS } from "../contract.mjs";
import { LOWER_SHA256, assertExactKeys, isObject } from "./core.mjs";

function validateContextProjectionResult(record, label) {
  assertExactKeys(record.result, ["cases"], `${label}.result`);
  if (!Array.isArray(record.result.cases) || record.result.cases.length > 32) {
    throw new Error(`${label}.result.cases must be a bounded array`);
  }
  for (const [index, entry] of record.result.cases.entries()) {
    const caseLabel = `${label}.result.cases[${index}]`;
    if (!isObject(entry) || typeof entry.kind !== "string") {
      throw new Error(`${caseLabel} must be an object with string kind`);
    }
    // Each context-projection case record contains exactly {kind, result}
    assertExactKeys(entry, ["kind", "result"], caseLabel);
    if (!isObject(entry.result)) {
      throw new Error(`${caseLabel}.result must be an object`);
    }
    // Permit arbitrary context-projection result fields; deep validation is
    // semantic parity (oracle vs candidate byte-identical), not structural rejection.
    // Bound check: result must be serializable within the probe output bound.
    if (Buffer.byteLength(canonicalizeJson(entry.result), "utf8") > CONTRACT_LIMITS.recordsBytes) {
      throw new Error(`${caseLabel}.result exceeds the harness bound`);
    }
  }
}

function validateTuiRenderResult(record, label) {
  assertExactKeys(record.result, ["frame", "scenario", "viewport"], `${label}.result`);
  const scenario = record.result.scenario;
  assertExactKeys(
    scenario,
    [
      "id",
      "input",
      "metrics",
      "model",
      "pane_present",
      "pending_approval",
      "provider",
      "scroll_offset",
      "status",
      "transcript_lines",
    ],
    `${label}.result.scenario`,
  );
  if (typeof scenario.id !== "string" || scenario.id.length === 0) {
    throw new Error(`${label}.result.scenario.id must be a non-empty string`);
  }
  if (!Array.isArray(scenario.transcript_lines) || scenario.transcript_lines.length > 200) {
    throw new Error(`${label}.result.scenario.transcript_lines must be a bounded array`);
  }
  for (const line of scenario.transcript_lines) {
    if (typeof line !== "string") {
      throw new Error(`${label}.result.scenario.transcript_lines entries must be strings`);
    }
  }
  if (typeof scenario.input !== "string" || typeof scenario.status !== "string") {
    throw new Error(`${label}.result.scenario.input/status must be strings`);
  }
  if (!Number.isSafeInteger(scenario.scroll_offset) || scenario.scroll_offset < 0) {
    throw new Error(`${label}.result.scenario.scroll_offset must be a non-negative integer`);
  }
  if (scenario.pending_approval !== null && !Array.isArray(scenario.pending_approval)) {
    throw new Error(`${label}.result.scenario.pending_approval must be null or an array`);
  }
  if (typeof scenario.pane_present !== "boolean") {
    throw new Error(`${label}.result.scenario.pane_present must be a boolean`);
  }
  for (const key of ["provider", "model"]) {
    if (scenario[key] !== null && typeof scenario[key] !== "string") {
      throw new Error(`${label}.result.scenario.${key} must be null or a string`);
    }
  }
  const metrics = scenario.metrics;
  assertExactKeys(
    metrics,
    ["cached_tokens", "context_assembled", "input_tokens", "output_tokens", "provider_millis"],
    `${label}.result.scenario.metrics`,
  );
  for (const key of ["input_tokens", "output_tokens", "provider_millis"]) {
    if (!Number.isSafeInteger(metrics[key]) || metrics[key] < 0) {
      throw new Error(`${label}.result.scenario.metrics.${key} must be a non-negative integer`);
    }
  }
  for (const key of ["cached_tokens", "context_assembled"]) {
    if (metrics[key] !== null && (!Number.isSafeInteger(metrics[key]) || metrics[key] < 0)) {
      throw new Error(
        `${label}.result.scenario.metrics.${key} must be null or a non-negative integer`,
      );
    }
  }
  assertExactKeys(record.result.viewport, ["height", "width"], `${label}.result.viewport`);
  if (record.result.viewport.width !== 80 || record.result.viewport.height !== 24) {
    throw new Error(`${label}.result.viewport must be the fixed 80x24 viewport`);
  }
  if (!Array.isArray(record.result.frame) || record.result.frame.length !== 24) {
    throw new Error(`${label}.result.frame must be exactly 24 row strings`);
  }
  for (const row of record.result.frame) {
    if (typeof row !== "string" || row.length > 80) {
      throw new Error(`${label}.result.frame rows must be strings of at most 80 characters`);
    }
  }
}

function validateSessionReplayResult(record, label) {
  assertExactKeys(
    record.result,
    [
      "evidenceDigest",
      "model",
      "providerId",
      "recordedCount",
      "remainingCounts",
      "snapshotCount",
      "turn1Events",
      "turn2Events",
      "turn3Events",
    ],
    `${label}.result`,
  );
  if (typeof record.result.providerId !== "string" || record.result.providerId.length === 0) {
    throw new Error(`${label}.result.providerId must be a non-empty string`);
  }
  if (typeof record.result.model !== "string" || record.result.model.length === 0) {
    throw new Error(`${label}.result.model must be a non-empty string`);
  }
  if (!Array.isArray(record.result.remainingCounts) || record.result.remainingCounts.length !== 3) {
    throw new Error(`${label}.result.remainingCounts must be an array of length 3`);
  }
  for (const [index, value] of record.result.remainingCounts.entries()) {
    if (!Number.isInteger(value) || value < 0) {
      throw new Error(`${label}.result.remainingCounts[${index}] must be a non-negative integer`);
    }
  }
  for (const key of ["turn1Events", "turn2Events", "turn3Events"]) {
    if (!Array.isArray(record.result[key])) {
      throw new Error(`${label}.result.${key} must be an array`);
    }
  }
  if (!Number.isInteger(record.result.recordedCount) || record.result.recordedCount < 0) {
    throw new Error(`${label}.result.recordedCount must be a non-negative integer`);
  }
  if (!Number.isInteger(record.result.snapshotCount) || record.result.snapshotCount < 0) {
    throw new Error(`${label}.result.snapshotCount must be a non-negative integer`);
  }
  if (
    typeof record.result.evidenceDigest !== "string" ||
    !LOWER_SHA256.test(record.result.evidenceDigest)
  ) {
    throw new Error(`${label}.result.evidenceDigest must be a lowercase SHA-256 digest`);
  }
}

export { validateContextProjectionResult, validateSessionReplayResult, validateTuiRenderResult };
