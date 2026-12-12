#!/usr/bin/env node
// A/B/C benchmark harness for empirically evaluating pi tool-chaining arms
// (`baseline` vs `codemode` vs `dg_edg`) under HarnessMinusMinus Substitution
// Paradox accounting and strict C-1 cost honesty.
// Node.js built-ins only — zero external dependencies.
import { spawnSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { fileURLToPath } from "node:url";

const SCRIPT_PATH = fileURLToPath(import.meta.url);
const REPO_ROOT = path.resolve(path.dirname(SCRIPT_PATH), "..");

export const BENCH_ARMS = ["baseline", "codemode", "dg_edg"] as const;
export type BenchArm = (typeof BENCH_ARMS)[number];

export const BASE_PI_TOOLS = "read,edit,write,bash,grep,find,ls";
export const DEFAULT_EDG_EXT_PATH = path.resolve(
  REPO_ROOT,
  "scripts",
  "pi-extensions",
  "dg-edg.ts",
);
export const DEFAULT_TIMEOUT_MS = 120_000;
export const PARADOX_BREAK_EVEN_BAND_PCT = 5.0;

export interface BenchTask {
  id: string;
  title: string;
  setupFiles: Record<string, string>;
  prompt: string;
  verifyCmd: string;
}

export interface BuildArmArgvOptions {
  arm: BenchArm;
  prompt: string;
  taskId?: string;
  model?: string;
  piBin?: string;
  dgBin?: string;
  edgExtPath?: string;
  viaDgWrap?: boolean;
}

export interface PiStreamMetrics {
  paidCalls: number;
  inputTokens: number;
  outputTokens: number;
  cacheReadTokens: number;
  cacheWriteTokens: number;
  allTokens: number;
  uncachedTokens: number;
  costUsd: number | null;
  toolCallsTotal: number;
  nestedToolCalls: number;
  edgOmittedTurns: number;
  malformedLines: number;
}

export interface BenchRunRecord {
  taskId: string;
  arm: BenchArm;
  passed: boolean;
  exitCode: number | null;
  timedOut: boolean;
  durationMs: number;
  verifyExitCode: number | null;
  metrics: PiStreamMetrics;
  error?: string;
}

export type ParadoxVerdict =
  | "insufficient_data"
  | "quality_regressed"
  | "net_positive"
  | "break_even"
  | "net_negative";

export interface ArmSummary {
  arm: BenchArm;
  taskCount: number;
  successCount: number;
  successRate: number;
  totalAllTokens: number;
  meanAllTokens: number;
  totalUncachedTokens: number;
  totalInputTokens: number;
  totalOutputTokens: number;
  totalCacheReadTokens: number;
  totalCacheWriteTokens: number;
  totalPaidCalls: number;
  totalToolCalls: number;
  totalNestedToolCalls: number;
  totalEdgOmittedTurns: number;
  totalBypassedTurns: number;
  totalCostUsd: number | null;
  totalDurationMs: number;
}

export interface ArmContrast {
  arm: BenchArm;
  baselineArm: "baseline";
  pairedTaskCount: number;
  deltaSuccessPp: number;
  tokenSavingPct: number | null;
  uncachedTokenSavingPct: number | null;
  paidCallDelta: number;
  costDeltaUsd: number | null;
  paradoxVerdict: ParadoxVerdict;
  reason: string;
}

export interface AbComparisonSummary {
  arms: Record<string, ArmSummary>;
  contrasts: Record<string, ArmContrast>;
}

export interface PlannedRun {
  index: number;
  taskId: string;
  taskTitle: string;
  arm: BenchArm;
  argv: string[];
  verifyCmd: string;
  setupFilePaths: string[];
  timeoutMs: number;
}

export interface ExecutionPlan {
  mode: "dry-run";
  arms: BenchArm[];
  taskCount: number;
  plannedRunCount: number;
  model: string | null;
  piBin: string;
  dgBin: string;
  viaDgWrap: boolean;
  timeoutMs: number;
  edgExtPath: string;
  edgExtExists: boolean;
  runs: PlannedRun[];
}

export interface VerifyResult {
  passed: boolean;
  exitCode: number | null;
  timedOut: boolean;
  stdout: string;
  stderr: string;
  durationMs: number;
}

export interface CliOptions {
  arms: BenchArm[];
  suitePath: string | null;
  model: string | null;
  piBin: string;
  dgBin: string;
  edgExtPath: string;
  viaDgWrap: boolean;
  timeoutMs: number;
  outPath: string | null;
  dryRun: boolean;
  json: boolean;
  help: boolean;
}

// ---------------------------------------------------------------------------
// Built-in deterministic multi-step coding benchmark suite (pure Node, 0 deps)
// ---------------------------------------------------------------------------

export const DEFAULT_BENCH_SUITE: readonly BenchTask[] = [
  {
    id: "ts-lru-cache",
    title: "Fix LRU recency promotion and TTL expiry in TypeScript helper",
    setupFiles: {
      "package.json": JSON.stringify(
        { name: "bench-ts-lru-cache", private: true, type: "module" },
        null,
        2,
      ) + "\n",
      "src/index.ts": [
        'import { LruCache } from "./lru.ts";',
        'import type { LruOptions } from "./lru.ts";',
        "",
        "export { LruCache };",
        "export type { LruOptions };",
        "",
        "export function createCache<V>(opts: LruOptions): LruCache<V> {",
        "  return new LruCache<V>(opts);",
        "}",
        "",
      ].join("\n"),
      "src/lru.ts": [
        "export interface LruOptions {",
        "  maxSize: number;",
        "  ttlMs?: number;",
        "  now?: () => number;",
        "}",
        "",
        "interface Entry<V> {",
        "  value: V;",
        "  createdAt: number;",
        "}",
        "",
        "export class LruCache<V> {",
        "  private readonly maxSize: number;",
        "  private readonly ttlMs: number | undefined;",
        "  private readonly now: () => number;",
        "  private readonly store = new Map<string, Entry<V>>();",
        "",
        "  constructor(opts: LruOptions) {",
        "    if (!Number.isInteger(opts.maxSize) || opts.maxSize <= 0) {",
        '      throw new Error("maxSize must be a positive integer");',
        "    }",
        "    this.maxSize = opts.maxSize;",
        "    this.ttlMs = opts.ttlMs;",
        "    this.now = opts.now ?? (() => Date.now());",
        "  }",
        "",
        "  get(key: string): V | undefined {",
        "    const entry = this.store.get(key);",
        "    if (!entry) return undefined;",
        "    return entry.value;",
        "  }",
        "",
        "  set(key: string, value: V): void {",
        "    if (this.store.has(key)) {",
        "      this.store.delete(key);",
        "    } else if (this.store.size >= this.maxSize) {",
        "      const oldestKey = this.store.keys().next().value;",
        "      if (oldestKey !== undefined) {",
        "        this.store.delete(oldestKey);",
        "      }",
        "    }",
        "    this.store.set(key, { value, createdAt: this.now() });",
        "  }",
        "",
        "  get size(): number {",
        "    return this.store.size;",
        "  }",
        "}",
        "",
      ].join("\n"),
      "tests/lru.test.ts": [
        'import test from "node:test";',
        'import assert from "node:assert/strict";',
        'import { createCache } from "../src/index.ts";',
        "",
        'test("basic set, get, and overwrite preserve capacity", () => {',
        "  const cache = createCache<number>({ maxSize: 2 });",
        '  cache.set("a", 1);',
        '  cache.set("b", 2);',
        '  cache.set("a", 10);',
        '  assert.equal(cache.get("a"), 10);',
        '  assert.equal(cache.get("b"), 2);',
        "  assert.equal(cache.size, 2);",
        "});",
        "",
        'test("get promotes recency so least-recently-used key is evicted", () => {',
        "  const cache = createCache<number>({ maxSize: 2 });",
        '  cache.set("a", 1);',
        '  cache.set("b", 2);',
        '  assert.equal(cache.get("a"), 1);',
        '  cache.set("c", 3);',
        '  assert.equal(cache.get("b"), undefined);',
        '  assert.equal(cache.get("a"), 1);',
        '  assert.equal(cache.get("c"), 3);',
        "});",
        "",
        'test("expired entries return undefined and are excluded from size", () => {',
        "  let clock = 1_000;",
        "  const cache = createCache<string>({ maxSize: 3, ttlMs: 500, now: () => clock });",
        '  cache.set("k1", "v1");',
        "  clock += 499;",
        '  assert.equal(cache.get("k1"), "v1");',
        "  clock += 1;",
        '  assert.equal(cache.get("k1"), undefined);',
        "  assert.equal(cache.size, 0);",
        "});",
        "",
        'test("set purges expired entries before evicting live entries", () => {',
        "  let clock = 0;",
        "  const cache = createCache<string>({ maxSize: 2, ttlMs: 100, now: () => clock });",
        '  cache.set("old", "x");',
        "  clock = 60;",
        '  cache.set("fresh", "y");',
        "  clock = 70;",
        '  assert.equal(cache.get("old"), "x");',
        "  clock = 110;",
        '  cache.set("new", "z");',
        '  assert.equal(cache.get("old"), undefined);',
        '  assert.equal(cache.get("fresh"), "y");',
        '  assert.equal(cache.get("new"), "z");',
        "  assert.equal(cache.size, 2);",
        "});",
        "",
      ].join("\n"),
    },
    prompt:
      "Inspect src/index.ts, src/lru.ts, and tests/lru.test.ts, then run `node --test tests/lru.test.ts` to observe the failures. Fix LruCache in src/lru.ts (do not modify tests/lru.test.ts) so recency promotion, TTL expiration, size reporting, and expired-entry eviction all work correctly, then re-run `node --test tests/lru.test.ts` to verify all tests pass.",
    verifyCmd: "node --test tests/lru.test.ts",
  },
  {
    id: "ts-config-validator",
    title: "Implement strict config schema validation and env override parsing",
    setupFiles: {
      "package.json": JSON.stringify(
        { name: "bench-ts-config-validator", private: true, type: "module" },
        null,
        2,
      ) + "\n",
      "src/schema.ts": [
        "export const MIN_PORT = 1;",
        "export const MAX_PORT = 65535;",
        'export const ALLOWED_MODES = ["dev", "staging", "prod"] as const;',
        "export type AppMode = (typeof ALLOWED_MODES)[number];",
        "",
        "export interface AppConfig {",
        "  host: string;",
        "  port: number;",
        "  mode: AppMode;",
        "  maxRetries: number;",
        "}",
        "",
        "export type ParseResult =",
        "  | { ok: true; config: AppConfig }",
        "  | { ok: false; errors: string[] };",
        "",
      ].join("\n"),
      "src/validate.ts": [
        'import { ALLOWED_MODES, MAX_PORT, MIN_PORT } from "./schema.ts";',
        'import type { AppConfig, AppMode, ParseResult } from "./schema.ts";',
        "",
        "export function parseConfig(",
        "  raw: Record<string, unknown>,",
        "  _env: Record<string, string | undefined> = {},",
        "): ParseResult {",
        "  void ALLOWED_MODES;",
        "  void MIN_PORT;",
        "  void MAX_PORT;",
        "  const config: AppConfig = {",
        '    host: String(raw.host ?? "127.0.0.1"),',
        "    port: Number(raw.port ?? 3000),",
        '    mode: String(raw.mode ?? "dev") as AppMode,',
        "    maxRetries: Number(raw.maxRetries ?? 3),",
        "  };",
        "  return { ok: true, config };",
        "}",
        "",
      ].join("\n"),
      "tests/validate.test.ts": [
        'import test from "node:test";',
        'import assert from "node:assert/strict";',
        'import { parseConfig } from "../src/validate.ts";',
        "",
        'test("accepts valid config object", () => {',
        '  const res = parseConfig({ host: "localhost", port: 8080, mode: "staging", maxRetries: 2 });',
        "  assert.deepEqual(res, {",
        "    ok: true,",
        '    config: { host: "localhost", port: 8080, mode: "staging", maxRetries: 2 },',
        "  });",
        "});",
        "",
        'test("rejects out-of-range, float, and non-numeric ports", () => {',
        '  for (const badPort of [0, -1, 65536, 80.5, "abc", Number.NaN]) {',
        '    const res = parseConfig({ host: "127.0.0.1", port: badPort, mode: "dev", maxRetries: 1 });',
        "    assert.equal(res.ok, false, `expected failure for port=${String(badPort)}`);",
        "    if (!res.ok) assert.ok(res.errors.length >= 1);",
        "  }",
        "});",
        "",
        'test("rejects blank host, unknown mode, and invalid maxRetries", () => {',
        '  const res = parseConfig({ host: "   ", port: 3000, mode: "qa", maxRetries: -2 });',
        "  assert.equal(res.ok, false);",
        "  if (!res.ok) {",
        "    assert.ok(res.errors.length >= 3, `expected >= 3 errors, got ${res.errors.length}`);",
        "  }",
        "});",
        "",
        'test("applies valid APP_HOST, APP_PORT, APP_MODE, APP_MAX_RETRIES env overrides", () => {',
        "  const res = parseConfig(",
        '    { host: "127.0.0.1", port: 3000, mode: "dev", maxRetries: 1 },',
        '    { APP_HOST: "0.0.0.0", APP_PORT: "9090", APP_MODE: "prod", APP_MAX_RETRIES: "5" },',
        "  );",
        "  assert.deepEqual(res, {",
        "    ok: true,",
        '    config: { host: "0.0.0.0", port: 9090, mode: "prod", maxRetries: 5 },',
        "  });",
        "});",
        "",
        'test("rejects invalid env overrides without throwing", () => {',
        "  const res = parseConfig(",
        '    { host: "127.0.0.1", port: 3000, mode: "dev", maxRetries: 1 },',
        '    { APP_PORT: "99999", APP_MODE: "invalid", APP_MAX_RETRIES: "1.5" },',
        "  );",
        "  assert.equal(res.ok, false);",
        "  if (!res.ok) {",
        "    assert.ok(res.errors.length >= 3, `expected >= 3 errors, got ${res.errors.length}`);",
        "  }",
        "});",
        "",
      ].join("\n"),
    },
    prompt:
      "Read src/schema.ts, src/validate.ts, and tests/validate.test.ts. Implement strict input validation and APP_HOST/APP_PORT/APP_MODE/APP_MAX_RETRIES environment override parsing in src/validate.ts (collect all validation errors in `{ ok: false, errors }` without throwing; do not modify tests/validate.test.ts). Run `node --test tests/validate.test.ts` until all tests pass.",
    verifyCmd: "node --test tests/validate.test.ts",
  },
  {
    id: "ts-semver-range",
    title: "Fix semver parsing, numeric ordering, and caret range edge cases with dual verification",
    setupFiles: {
      "package.json": JSON.stringify(
        { name: "bench-ts-semver-range", private: true, type: "module" },
        null,
        2,
      ) + "\n",
      "src/parse.ts": [
        "export interface Semver {",
        "  major: number;",
        "  minor: number;",
        "  patch: number;",
        "}",
        "",
        "export function parseSemver(input: string): Semver | null {",
        "  const trimmed = input.trim();",
        "  const m = /^(\\d+)\\.(\\d+)\\.(\\d+)$/.exec(trimmed);",
        "  if (!m) return null;",
        "  return {",
        "    major: Number(m[1]),",
        "    minor: Number(m[2]),",
        "    patch: Number(m[3]),",
        "  };",
        "}",
        "",
        "export function compareSemver(a: Semver, b: Semver): -1 | 0 | 1 {",
        "  const sa = `${a.major}.${a.minor}.${a.patch}`;",
        "  const sb = `${b.major}.${b.minor}.${b.patch}`;",
        "  if (sa < sb) return -1;",
        "  if (sa > sb) return 1;",
        "  return 0;",
        "}",
        "",
      ].join("\n"),
      "src/range.ts": [
        'import { compareSemver, parseSemver } from "./parse.ts";',
        'import type { Semver } from "./parse.ts";',
        "",
        "function satisfiesClause(v: Semver, clause: string): boolean {",
        '  if (clause.startsWith("^")) {',
        "    const base = parseSemver(clause.slice(1));",
        "    if (!base) return false;",
        "    const upper: Semver = { major: base.major + 1, minor: 0, patch: 0 };",
        "    return compareSemver(v, base) >= 0 && compareSemver(v, upper) < 0;",
        "  }",
        '  if (clause.startsWith("~")) {',
        "    const base = parseSemver(clause.slice(1));",
        "    if (!base) return false;",
        "    const upper: Semver = { major: base.major, minor: base.minor + 1, patch: 0 };",
        "    return compareSemver(v, base) >= 0 && compareSemver(v, upper) < 0;",
        "  }",
        '  if (clause.startsWith(">=")) {',
        "    const base = parseSemver(clause.slice(2));",
        "    return base !== null && compareSemver(v, base) >= 0;",
        "  }",
        '  if (clause.startsWith("<=")) {',
        "    const base = parseSemver(clause.slice(2));",
        "    return base !== null && compareSemver(v, base) <= 0;",
        "  }",
        '  if (clause.startsWith(">")) {',
        "    const base = parseSemver(clause.slice(1));",
        "    return base !== null && compareSemver(v, base) > 0;",
        "  }",
        '  if (clause.startsWith("<")) {',
        "    const base = parseSemver(clause.slice(1));",
        "    return base !== null && compareSemver(v, base) < 0;",
        "  }",
        '  const exact = parseSemver(clause.startsWith("=") ? clause.slice(1) : clause);',
        "  return exact !== null && compareSemver(v, exact) === 0;",
        "}",
        "",
        "export function satisfies(version: string, range: string): boolean {",
        "  const v = parseSemver(version);",
        "  if (!v) return false;",
        "  const clauses = range.trim().split(/\\s+/).filter(Boolean);",
        "  if (clauses.length === 0) return false;",
        "  return clauses.every((clause) => satisfiesClause(v, clause));",
        "}",
        "",
      ].join("\n"),
      "tests/semver.test.ts": [
        'import test from "node:test";',
        'import assert from "node:assert/strict";',
        'import { compareSemver, parseSemver } from "../src/parse.ts";',
        'import { satisfies } from "../src/range.ts";',
        "",
        'test("parseSemver rejects leading zeros while accepting 0.0.0", () => {',
        '  assert.deepEqual(parseSemver("0.0.0"), { major: 0, minor: 0, patch: 0 });',
        '  assert.equal(parseSemver("01.2.3"), null);',
        '  assert.equal(parseSemver("1.02.3"), null);',
        '  assert.equal(parseSemver("1.2.03"), null);',
        "});",
        "",
        'test("compareSemver orders components numerically, not lexicographically", () => {',
        '  const v12 = parseSemver("1.2.0");',
        '  const v110 = parseSemver("1.10.0");',
        "  assert.ok(v12 && v110);",
        "  assert.equal(compareSemver(v110, v12), 1);",
        "  assert.equal(compareSemver(v12, v110), -1);",
        "});",
        "",
        'test("caret range handles 0.y.z and 0.0.z semantics", () => {',
        '  assert.equal(satisfies("0.2.9", "^0.2.3"), true);',
        '  assert.equal(satisfies("0.3.0", "^0.2.3"), false);',
        '  assert.equal(satisfies("0.0.3", "^0.0.3"), true);',
        '  assert.equal(satisfies("0.0.4", "^0.0.3"), false);',
        '  assert.equal(satisfies("1.9.4", "^1.2.3"), true);',
        '  assert.equal(satisfies("2.0.0", "^1.2.3"), false);',
        "});",
        "",
        'test("tilde and compound ranges work with multi-digit versions", () => {',
        '  assert.equal(satisfies("1.10.0", ">=1.2.0 <2.0.0"), true);',
        '  assert.equal(satisfies("1.2.11", "~1.2.3"), true);',
        '  assert.equal(satisfies("1.3.0", "~1.2.3"), false);',
        "});",
        "",
      ].join("\n"),
      "scripts/smoke-check.ts": [
        'import { compareSemver, parseSemver } from "../src/parse.ts";',
        'import { satisfies } from "../src/range.ts";',
        "",
        "const checks: Array<[string, boolean]> = [",
        '  ["reject-leading-zero", parseSemver("02.0.0") === null],',
        '  ["numeric-minor-order", compareSemver({ major: 1, minor: 10, patch: 0 }, { major: 1, minor: 2, patch: 0 }) === 1],',
        '  ["caret-zero-minor-bound", satisfies("0.4.0", "^0.3.1") === false],',
        '  ["caret-zero-patch-bound", satisfies("0.0.5", "^0.0.4") === false],',
        '  ["compound-range-ok", satisfies("1.12.0", ">=1.2.0 <2.0.0") === true],',
        "];",
        "",
        "const failed = checks.filter(([, ok]) => !ok).map(([name]) => name);",
        "if (failed.length > 0) {",
        '  console.error(`smoke-check failed: ${failed.join(", ")}`);',
        "  process.exit(1);",
        "}",
        'console.log("smoke-check: ok");',
        "",
      ].join("\n"),
    },
    prompt:
      "Inspect src/parse.ts, src/range.ts, tests/semver.test.ts, and scripts/smoke-check.ts. Fix leading-zero validation and numeric comparison in src/parse.ts and caret range upper bounds (`^0.y.z` and `^0.0.z`) in src/range.ts (do not modify tests/semver.test.ts or scripts/smoke-check.ts). Verify with both `node --test tests/semver.test.ts` and `node scripts/smoke-check.ts`.",
    verifyCmd: "node --test tests/semver.test.ts && node scripts/smoke-check.ts",
  },
];

// ---------------------------------------------------------------------------
// Argv builder for baseline / codemode / dg_edg (+ optional dg wrap)
// ---------------------------------------------------------------------------

export function isBenchArm(value: string): value is BenchArm {
  return (BENCH_ARMS as readonly string[]).includes(value);
}

export function buildArmArgv(opts: BuildArmArgvOptions): string[] {
  if (!isBenchArm(opts.arm)) {
    throw new Error(
      `Invalid arm "${String(opts.arm)}" (expected one of: ${BENCH_ARMS.join(", ")})`,
    );
  }
  const piBin = opts.piBin && opts.piBin.trim().length > 0 ? opts.piBin.trim() : "pi";
  const dgBin = opts.dgBin && opts.dgBin.trim().length > 0 ? opts.dgBin.trim() : "dg";
  const prompt = opts.prompt;
  const promptNeedsSeparator = prompt.startsWith("-") || prompt.startsWith("@");

  const piArgv: string[] = [piBin, "-p"];
  if (!promptNeedsSeparator) {
    piArgv.push(prompt);
  }
  piArgv.push("--mode", "json", "--no-session");

  if (opts.model && opts.model.trim().length > 0) {
    piArgv.push("--model", opts.model.trim());
  }

  if (opts.arm === "baseline") {
    piArgv.push("--tools", BASE_PI_TOOLS);
  } else if (opts.arm === "codemode") {
    piArgv.push("--tools", `${BASE_PI_TOOLS},codemode`);
  } else {
    const resolvedExt = path.resolve(opts.edgExtPath ?? DEFAULT_EDG_EXT_PATH);
    piArgv.push("-e", resolvedExt, "--tools", `${BASE_PI_TOOLS},dg_edg_run`);
  }

  if (promptNeedsSeparator) {
    piArgv.push("--", prompt);
  }

  if (!opts.viaDgWrap) {
    return piArgv;
  }

  const taskSlug = (opts.taskId ?? "task").replace(/[^A-Za-z0-9_.-]+/g, "-");
  return [
    dgBin,
    "wrap",
    "--route",
    "file_select",
    "--tool-class",
    "file_edit",
    "--role",
    "coder",
    "--label",
    `bench-${opts.arm}-${taskSlug}`,
    "--",
    ...piArgv,
  ];
}

// ---------------------------------------------------------------------------
// pi --mode json NDJSON parser (strict C-1 cost honesty + EDG cert tracking)
// ---------------------------------------------------------------------------

function asRecord(value: unknown): Record<string, unknown> | null {
  return typeof value === "object" && value !== null && !Array.isArray(value)
    ? (value as Record<string, unknown>)
    : null;
}

function readNonNegNumber(obj: Record<string, unknown> | null, keys: readonly string[]): number | null {
  if (!obj) return null;
  for (const key of keys) {
    const v = obj[key];
    if (typeof v === "number" && Number.isFinite(v) && v >= 0) {
      return v;
    }
  }
  return null;
}

function readNonEmptyString(obj: Record<string, unknown> | null, keys: readonly string[]): string | null {
  if (!obj) return null;
  for (const key of keys) {
    const v = obj[key];
    if (typeof v === "string" && v.length > 0) {
      return v;
    }
  }
  return null;
}

function roundUsd(value: number): number {
  return Math.round(value * 1e9) / 1e9;
}

function round2(value: number): number {
  return Math.round(value * 100) / 100;
}

function extractUsageCostUsd(usage: Record<string, unknown>, callAllTokens: number): number | null {
  const direct = readNonNegNumber(usage, ["costUsd", "cost_usd"]);
  if (direct !== null) return direct;

  const rawCost = usage.cost;
  if (typeof rawCost === "number" && Number.isFinite(rawCost) && rawCost >= 0) {
    return rawCost;
  }
  const costObj = asRecord(rawCost);
  if (!costObj) return null;

  const total = readNonNegNumber(costObj, ["total", "totalUsd", "total_usd"]);
  if (total === null) return null;

  // In pi-ai, unpriced custom/catalog models default cost.total to 0 without
  // totalFromProvider=true. Treat 0 cost with >0 tokens and unconfirmed provider
  // billing as missing under strict C-1 honesty.
  if (total === 0 && costObj.totalFromProvider !== true && callAllTokens > 0) {
    return null;
  }
  return total;
}

function extractCertOmittedTurns(container: Record<string, unknown> | null): {
  omittedTurns: number;
  certToolCallId: string | null;
} | null {
  if (!container) return null;

  const directCert = asRecord(container.dgate_edg_cert) ?? asRecord(container.cert);
  if (directCert) {
    const omitted = readNonNegNumber(directCert, ["omittedTurns", "omitted_turns"]);
    if (omitted !== null) {
      return {
        omittedTurns: omitted,
        certToolCallId: readNonEmptyString(directCert, ["toolCallId", "tool_call_id", "runId", "run_id"]),
      };
    }
  }

  const omittedDirect = readNonNegNumber(container, ["omittedTurns", "omitted_turns"]);
  if (omittedDirect !== null) {
    return {
      omittedTurns: omittedDirect,
      certToolCallId: readNonEmptyString(container, ["toolCallId", "tool_call_id", "runId", "run_id"]),
    };
  }
  return null;
}

export function parsePiJsonStream(ndjson: string): PiStreamMetrics {
  let paidCalls = 0;
  let inputTokens = 0;
  let outputTokens = 0;
  let cacheReadTokens = 0;
  let cacheWriteTokens = 0;
  let costSum = 0;
  let anyCostMissing = false;

  let toolCallsTotal = 0;
  let nestedToolCalls = 0;
  let edgOmittedTurns = 0;
  let malformedLines = 0;

  const turnEndAssistantMessages: Record<string, unknown>[] = [];
  const seenToolEndIds = new Set<string>();
  const seenCertIds = new Set<string>();
  const activeEdgToolCallIds: string[] = [];
  const currentActiveEdgId = (): string | null =>
    activeEdgToolCallIds.length > 0 ? activeEdgToolCallIds[activeEdgToolCallIds.length - 1] : null;

  const recordAssistantMessage = (msg: Record<string, unknown>): void => {
    paidCalls += 1;
    const usage = asRecord(msg.usage);
    if (!usage) {
      anyCostMissing = true;
      return;
    }
    const inp = readNonNegNumber(usage, ["input", "input_tokens", "inputTokens"]) ?? 0;
    const out = readNonNegNumber(usage, ["output", "output_tokens", "outputTokens"]) ?? 0;
    const cr =
      readNonNegNumber(usage, [
        "cacheRead",
        "cache_read",
        "cacheReadTokens",
        "cache_read_tokens",
      ]) ?? 0;
    const cw =
      readNonNegNumber(usage, [
        "cacheWrite",
        "cache_write",
        "cacheWriteTokens",
        "cache_write_tokens",
      ]) ?? 0;

    inputTokens += inp;
    outputTokens += out;
    cacheReadTokens += cr;
    cacheWriteTokens += cw;

    const callAllTokens = inp + out + cr + cw;
    const callCost = extractUsageCostUsd(usage, callAllTokens);
    if (callCost === null) {
      anyCostMissing = true;
    } else {
      costSum += callCost;
    }
  };

  const recordCertIfUnseen = (omittedTurns: number, dedupeKey: string | null): void => {
    if (dedupeKey !== null) {
      if (seenCertIds.has(dedupeKey)) return;
      seenCertIds.add(dedupeKey);
    }
    edgOmittedTurns += omittedTurns;
  };

  for (const rawLine of ndjson.split(/\r?\n/)) {
    const line = rawLine.trim();
    if (line.length === 0) continue;

    let parsed: unknown;
    try {
      parsed = JSON.parse(line);
    } catch {
      malformedLines += 1;
      continue;
    }

    const ev = asRecord(parsed);
    if (!ev) {
      malformedLines += 1;
      continue;
    }

    const evType = typeof ev.type === "string" ? ev.type : "";

    if (evType === "message_end" || evType === "message") {
      const msg = asRecord(ev.message);
      if (!msg) continue;
      if (msg.role === "assistant") {
        recordAssistantMessage(msg);
      } else if (msg.role === "toolResult") {
        const tcId = readNonEmptyString(msg, ["toolCallId", "tool_call_id"]);
        if (tcId === null || !seenToolEndIds.has(tcId)) {
          toolCallsTotal += 1;
          if (tcId !== null) seenToolEndIds.add(tcId);
          const parentId =
            readNonEmptyString(msg, ["parentToolCallId", "parent_tool_call_id"]) ??
            readNonEmptyString(ev, ["parentToolCallId", "parent_tool_call_id"]);
          if (parentId !== null) nestedToolCalls += 1;
        }
        const details = asRecord(msg.details);
        const cert = extractCertOmittedTurns(details) ?? extractCertOmittedTurns(msg);
        if (cert) {
          recordCertIfUnseen(cert.omittedTurns, tcId ?? cert.certToolCallId);
        }
      }
      continue;
    }

    if (evType === "turn_end") {
      const msg = asRecord(ev.message);
      if (msg && msg.role === "assistant") {
        turnEndAssistantMessages.push(msg);
      }
      continue;
    }

    if (evType === "tool_execution_start") {
      const toolName = readNonEmptyString(ev, ["toolName", "tool_name"]);
      const tcId = readNonEmptyString(ev, ["toolCallId", "tool_call_id"]);
      if (toolName === "dg_edg_run" && tcId !== null) {
        activeEdgToolCallIds.push(tcId);
      }
      continue;
    }

    if (evType === "tool_execution_end") {
      const tcId = readNonEmptyString(ev, ["toolCallId", "tool_call_id"]);
      const toolName = readNonEmptyString(ev, ["toolName", "tool_name"]);
      if (tcId === null || !seenToolEndIds.has(tcId)) {
        toolCallsTotal += 1;
        if (tcId !== null) seenToolEndIds.add(tcId);
        const parentId = readNonEmptyString(ev, ["parentToolCallId", "parent_tool_call_id"]);
        if (parentId !== null) {
          nestedToolCalls += 1;
        }
      }

      const result = asRecord(ev.result);
      const details = asRecord(result?.details);
      const structured = asRecord(result?.structuredContent);
      const cert =
        extractCertOmittedTurns(details) ??
        extractCertOmittedTurns(structured) ??
        (toolName === "dg_edg_run" ? extractCertOmittedTurns(result) : null);
      if (cert) {
        recordCertIfUnseen(cert.omittedTurns, tcId ?? cert.certToolCallId);
      }
      if (tcId !== null) {
        const idx = activeEdgToolCallIds.lastIndexOf(tcId);
        if (idx >= 0) activeEdgToolCallIds.splice(idx, 1);
      }
      continue;
    }

    if (evType === "dgate_edg_cert") {
      const cert = extractCertOmittedTurns(ev);
      if (cert) {
        recordCertIfUnseen(cert.omittedTurns, cert.certToolCallId ?? currentActiveEdgId());
      }
      continue;
    }

    if (evType === "custom" && ev.customType === "dgate_edg_cert") {
      const cert = extractCertOmittedTurns(asRecord(ev.data));
      if (cert) {
        recordCertIfUnseen(cert.omittedTurns, cert.certToolCallId ?? currentActiveEdgId());
      }
      continue;
    }

    if (evType === "entry_appended") {
      const entry = asRecord(ev.entry);
      if (entry && entry.type === "custom" && entry.customType === "dgate_edg_cert") {
        const cert = extractCertOmittedTurns(asRecord(entry.data));
        if (cert) {
          recordCertIfUnseen(cert.omittedTurns, cert.certToolCallId ?? currentActiveEdgId());
        }
      }
      continue;
    }

    // Fallback for any custom event carrying a top-level `dgate_edg_cert` field
    if ("dgate_edg_cert" in ev) {
      const cert = extractCertOmittedTurns(ev);
      if (cert) {
        recordCertIfUnseen(cert.omittedTurns, cert.certToolCallId ?? currentActiveEdgId());
      }
    }
  }

  // Fallback for synthetic fixtures that emit only `turn_end` without `message_end`
  if (paidCalls === 0 && turnEndAssistantMessages.length > 0) {
    for (const msg of turnEndAssistantMessages) {
      recordAssistantMessage(msg);
    }
  }

  const allTokens = inputTokens + outputTokens + cacheReadTokens + cacheWriteTokens;
  const uncachedTokens = inputTokens + outputTokens;
  const costUsd = paidCalls > 0 && !anyCostMissing ? roundUsd(costSum) : null;

  return {
    paidCalls,
    inputTokens,
    outputTokens,
    cacheReadTokens,
    cacheWriteTokens,
    allTokens,
    uncachedTokens,
    costUsd,
    toolCallsTotal,
    nestedToolCalls,
    edgOmittedTurns,
    malformedLines,
  };
}

// ---------------------------------------------------------------------------
// HarnessMinusMinus Substitution Paradox A/B/C summary & paired contrasts
// ---------------------------------------------------------------------------

function aggregateArm(arm: BenchArm, armRecords: BenchRunRecord[]): ArmSummary {
  const taskCount = armRecords.length;
  let successCount = 0;
  let totalAllTokens = 0;
  let totalUncachedTokens = 0;
  let totalInputTokens = 0;
  let totalOutputTokens = 0;
  let totalCacheReadTokens = 0;
  let totalCacheWriteTokens = 0;
  let totalPaidCalls = 0;
  let totalToolCalls = 0;
  let totalNestedToolCalls = 0;
  let totalEdgOmittedTurns = 0;
  let totalBypassedTurns = 0;
  let totalDurationMs = 0;
  let costSum = 0;
  let anyCostMissing = taskCount === 0;

  for (const r of armRecords) {
    if (r.passed) successCount += 1;
    totalAllTokens += r.metrics.allTokens;
    totalUncachedTokens += r.metrics.uncachedTokens;
    totalInputTokens += r.metrics.inputTokens;
    totalOutputTokens += r.metrics.outputTokens;
    totalCacheReadTokens += r.metrics.cacheReadTokens;
    totalCacheWriteTokens += r.metrics.cacheWriteTokens;
    totalPaidCalls += r.metrics.paidCalls;
    totalToolCalls += r.metrics.toolCallsTotal;
    totalNestedToolCalls += r.metrics.nestedToolCalls;
    totalEdgOmittedTurns += r.metrics.edgOmittedTurns;
    totalBypassedTurns +=
      r.metrics.edgOmittedTurns > 0
        ? r.metrics.edgOmittedTurns
        : r.arm === "codemode"
          ? r.metrics.nestedToolCalls
          : 0;
    totalDurationMs += r.durationMs;

    if (r.metrics.costUsd === null || !Number.isFinite(r.metrics.costUsd)) {
      anyCostMissing = true;
    } else {
      costSum += r.metrics.costUsd;
    }
  }

  return {
    arm,
    taskCount,
    successCount,
    successRate: taskCount > 0 ? round2((successCount / taskCount) * 100) / 100 : 0,
    totalAllTokens,
    meanAllTokens: taskCount > 0 ? round2(totalAllTokens / taskCount) : 0,
    totalUncachedTokens,
    totalInputTokens,
    totalOutputTokens,
    totalCacheReadTokens,
    totalCacheWriteTokens,
    totalPaidCalls,
    totalToolCalls,
    totalNestedToolCalls,
    totalEdgOmittedTurns,
    totalBypassedTurns,
    totalCostUsd: anyCostMissing ? null : roundUsd(costSum),
    totalDurationMs,
  };
}

function classifyParadoxVerdict(
  pairedTaskCount: number,
  baselineAllTokens: number,
  deltaSuccessPp: number,
  tokenSavingPct: number | null,
): { paradoxVerdict: ParadoxVerdict; reason: string } {
  if (pairedTaskCount === 0 || baselineAllTokens === 0 || tokenSavingPct === null) {
    return {
      paradoxVerdict: "insufficient_data",
      reason:
        pairedTaskCount === 0
          ? "no paired tasks with baseline"
          : "baseline totalAllTokens is 0",
    };
  }
  if (deltaSuccessPp < 0) {
    return {
      paradoxVerdict: "quality_regressed",
      reason: `CCS zero-regret check failed: success regressed by ${deltaSuccessPp.toFixed(2)}pp`,
    };
  }
  if (tokenSavingPct > PARADOX_BREAK_EVEN_BAND_PCT) {
    return {
      paradoxVerdict: "net_positive",
      reason: `non-regressing quality (${deltaSuccessPp >= 0 ? "+" : ""}${deltaSuccessPp.toFixed(2)}pp) with ${tokenSavingPct.toFixed(2)}% all-token savings`,
    };
  }
  if (Math.abs(tokenSavingPct) <= PARADOX_BREAK_EVEN_BAND_PCT) {
    return {
      paradoxVerdict: "break_even",
      reason: `non-regressing quality with ${tokenSavingPct.toFixed(2)}% all-token delta inside ±${PARADOX_BREAK_EVEN_BAND_PCT.toFixed(1)}% band`,
    };
  }
  return {
    paradoxVerdict: "net_negative",
    reason: `Substitution Paradox triggered: all-token usage increased by ${Math.abs(tokenSavingPct).toFixed(2)}% vs baseline`,
  };
}

export function summarizeAbComparison(records: readonly BenchRunRecord[]): AbComparisonSummary {
  const grouped = new Map<BenchArm, BenchRunRecord[]>();
  for (const r of records) {
    const list = grouped.get(r.arm);
    if (list) list.push(r);
    else grouped.set(r.arm, [r]);
  }

  const orderedArms: BenchArm[] = [
    ...BENCH_ARMS.filter((arm) => grouped.has(arm)),
    ...Array.from(grouped.keys()).filter((arm) => !BENCH_ARMS.includes(arm)),
  ];

  const arms: Record<string, ArmSummary> = {};
  for (const arm of orderedArms) {
    arms[arm] = aggregateArm(arm, grouped.get(arm) ?? []);
  }

  const baselineRecords = grouped.get("baseline") ?? [];
  const baselineByTask = new Map<string, BenchRunRecord>();
  for (const r of baselineRecords) {
    baselineByTask.set(r.taskId, r);
  }

  const contrasts: Record<string, ArmContrast> = {};
  for (const arm of orderedArms) {
    if (arm === "baseline") continue;
    const armRecords = grouped.get(arm) ?? [];
    const armByTask = new Map<string, BenchRunRecord>();
    for (const r of armRecords) {
      armByTask.set(r.taskId, r);
    }

    const pairedIds: string[] = [];
    for (const taskId of armByTask.keys()) {
      if (baselineByTask.has(taskId)) {
        pairedIds.push(taskId);
      }
    }

    const pairedTaskCount = pairedIds.length;
    let baseSuccess = 0;
    let armSuccess = 0;
    let baseAllTokens = 0;
    let armAllTokens = 0;
    let baseUncached = 0;
    let armUncached = 0;
    let basePaidCalls = 0;
    let armPaidCalls = 0;
    let baseCostSum = 0;
    let armCostSum = 0;
    let anyCostMissing = pairedTaskCount === 0;

    for (const taskId of pairedIds) {
      const b = baselineByTask.get(taskId)!;
      const a = armByTask.get(taskId)!;
      if (b.passed) baseSuccess += 1;
      if (a.passed) armSuccess += 1;
      baseAllTokens += b.metrics.allTokens;
      armAllTokens += a.metrics.allTokens;
      baseUncached += b.metrics.uncachedTokens;
      armUncached += a.metrics.uncachedTokens;
      basePaidCalls += b.metrics.paidCalls;
      armPaidCalls += a.metrics.paidCalls;

      if (b.metrics.costUsd === null || a.metrics.costUsd === null) {
        anyCostMissing = true;
      } else {
        baseCostSum += b.metrics.costUsd;
        armCostSum += a.metrics.costUsd;
      }
    }

    const deltaSuccessPp =
      pairedTaskCount > 0 ? round2(((armSuccess - baseSuccess) / pairedTaskCount) * 100) : 0;
    const tokenSavingPct =
      pairedTaskCount > 0 && baseAllTokens > 0
        ? round2(((baseAllTokens - armAllTokens) / baseAllTokens) * 100)
        : null;
    const uncachedTokenSavingPct =
      pairedTaskCount > 0 && baseUncached > 0
        ? round2(((baseUncached - armUncached) / baseUncached) * 100)
        : null;
    const paidCallDelta = armPaidCalls - basePaidCalls;
    const costDeltaUsd = anyCostMissing ? null : roundUsd(armCostSum - baseCostSum);

    const { paradoxVerdict, reason } = classifyParadoxVerdict(
      pairedTaskCount,
      baseAllTokens,
      deltaSuccessPp,
      tokenSavingPct,
    );

    contrasts[arm] = {
      arm,
      baselineArm: "baseline",
      pairedTaskCount,
      deltaSuccessPp,
      tokenSavingPct,
      uncachedTokenSavingPct,
      paidCallDelta,
      costDeltaUsd,
      paradoxVerdict,
      reason,
    };
  }

  return { arms, contrasts };
}

// ---------------------------------------------------------------------------
// Suite validation, isolated workspace helpers, and execution planner
// ---------------------------------------------------------------------------

export function validateBenchSuite(raw: unknown): BenchTask[] {
  const list = Array.isArray(raw)
    ? raw
    : asRecord(raw) && Array.isArray((raw as Record<string, unknown>).tasks)
      ? ((raw as Record<string, unknown>).tasks as unknown[])
      : null;

  if (!list || list.length === 0) {
    throw new Error("Benchmark suite must be a non-empty JSON array of tasks (or { tasks: [...] })");
  }

  const seenIds = new Set<string>();
  const tasks: BenchTask[] = [];

  for (let i = 0; i < list.length; i++) {
    const item = asRecord(list[i]);
    if (!item) {
      throw new Error(`Suite task at index ${i} must be an object`);
    }
    const id = typeof item.id === "string" ? item.id.trim() : "";
    const title = typeof item.title === "string" ? item.title.trim() : "";
    const prompt = typeof item.prompt === "string" ? item.prompt.trim() : "";
    const verifyCmd = typeof item.verifyCmd === "string" ? item.verifyCmd.trim() : "";
    const setupFiles = asRecord(item.setupFiles);

    if (!id) throw new Error(`Suite task at index ${i} is missing a non-empty "id"`);
    if (seenIds.has(id)) throw new Error(`Duplicate task id "${id}" in suite`);
    seenIds.add(id);
    if (!title) throw new Error(`Suite task "${id}" is missing a non-empty "title"`);
    if (!prompt) throw new Error(`Suite task "${id}" is missing a non-empty "prompt"`);
    if (!verifyCmd) throw new Error(`Suite task "${id}" is missing a non-empty "verifyCmd"`);
    if (!setupFiles) throw new Error(`Suite task "${id}" must define a "setupFiles" object`);

    const normalizedFiles: Record<string, string> = {};
    for (const [relPath, content] of Object.entries(setupFiles)) {
      if (typeof content !== "string") {
        throw new Error(`Suite task "${id}" setupFiles["${relPath}"] must be a string`);
      }
      if (relPath.length === 0 || path.isAbsolute(relPath)) {
        throw new Error(`Suite task "${id}" setupFiles path "${relPath}" must be relative`);
      }
      const norm = path.posix.normalize(relPath.replace(/\\/g, "/"));
      if (norm === ".." || norm.startsWith("../") || norm === ".") {
        throw new Error(`Suite task "${id}" setupFiles path "${relPath}" escapes workspace`);
      }
      normalizedFiles[relPath] = content;
    }

    tasks.push({ id, title, setupFiles: normalizedFiles, prompt, verifyCmd });
  }

  return tasks;
}

export function loadBenchSuite(suitePath: string | null): BenchTask[] {
  if (!suitePath) {
    return validateBenchSuite(DEFAULT_BENCH_SUITE);
  }
  const abs = path.resolve(suitePath);
  const rawText = fs.readFileSync(abs, "utf8");
  return validateBenchSuite(JSON.parse(rawText));
}

export function materializeTaskWorkspace(task: BenchTask): string {
  const safeSlug = task.id.replace(/[^A-Za-z0-9_.-]+/g, "-").slice(0, 40) || "task";
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), `dgate-bench-${safeSlug}-`));
  const resolvedRoot = path.resolve(dir);

  for (const [relPath, content] of Object.entries(task.setupFiles)) {
    const target = path.resolve(resolvedRoot, relPath);
    if (!target.startsWith(resolvedRoot + path.sep)) {
      fs.rmSync(resolvedRoot, { recursive: true, force: true });
      throw new Error(`Refusing to write outside temp workspace: ${relPath}`);
    }
    fs.mkdirSync(path.dirname(target), { recursive: true });
    fs.writeFileSync(target, content, "utf8");
  }
  return resolvedRoot;
}

function envWithCurrentNode(): NodeJS.ProcessEnv {
  const nodeDir = path.dirname(process.execPath);
  const currentPath = process.env.PATH ?? "";
  const parts = currentPath.split(path.delimiter).filter(Boolean);
  if (!parts.includes(nodeDir)) {
    parts.unshift(nodeDir);
  }
  const env: NodeJS.ProcessEnv = { ...process.env, PATH: parts.join(path.delimiter) };
  // Strip node:test recursion guards so child `node --test` verification commands
  // actually run their test files even when invoked inside an outer `node --test` run.
  delete env.NODE_TEST_CONTEXT;
  delete env.NODE_TEST_WORKER_ID;
  return env;
}

export function runVerifyCommand(
  verifyCmd: string,
  cwd: string,
  timeoutMs: number = 30_000,
): VerifyResult {
  const started = Date.now();
  const isWin = process.platform === "win32";
  const shellBin = isWin ? "cmd.exe" : "/bin/sh";
  const shellArgs = isWin ? ["/d", "/s", "/c", verifyCmd] : ["-c", verifyCmd];
  const res = spawnSync(shellBin, shellArgs, {
    cwd,
    encoding: "utf8",
    timeout: timeoutMs,
    maxBuffer: 16 * 1024 * 1024,
    env: envWithCurrentNode(),
  });
  const durationMs = Date.now() - started;
  const errCode = (res.error as NodeJS.ErrnoException | undefined)?.code;
  const timedOut = errCode === "ETIMEDOUT";
  const exitCode = res.status;
  return {
    passed: exitCode === 0 && !timedOut && !res.error,
    exitCode,
    timedOut,
    stdout: res.stdout ?? "",
    stderr: res.stderr ?? "",
    durationMs,
  };
}

export function buildExecutionPlan(
  tasks: readonly BenchTask[],
  opts: Pick<
    CliOptions,
    "arms" | "model" | "piBin" | "dgBin" | "edgExtPath" | "viaDgWrap" | "timeoutMs"
  >,
): ExecutionPlan {
  const resolvedExt = path.resolve(opts.edgExtPath);
  const runs: PlannedRun[] = [];
  let index = 0;

  for (const task of tasks) {
    for (const arm of opts.arms) {
      runs.push({
        index: index++,
        taskId: task.id,
        taskTitle: task.title,
        arm,
        argv: buildArmArgv({
          arm,
          prompt: task.prompt,
          taskId: task.id,
          model: opts.model ?? undefined,
          piBin: opts.piBin,
          dgBin: opts.dgBin,
          edgExtPath: resolvedExt,
          viaDgWrap: opts.viaDgWrap,
        }),
        verifyCmd: task.verifyCmd,
        setupFilePaths: Object.keys(task.setupFiles).sort(),
        timeoutMs: opts.timeoutMs,
      });
    }
  }

  return {
    mode: "dry-run",
    arms: [...opts.arms],
    taskCount: tasks.length,
    plannedRunCount: runs.length,
    model: opts.model,
    piBin: opts.piBin,
    dgBin: opts.dgBin,
    viaDgWrap: opts.viaDgWrap,
    timeoutMs: opts.timeoutMs,
    edgExtPath: resolvedExt,
    edgExtExists: fs.existsSync(resolvedExt),
    runs,
  };
}

// ---------------------------------------------------------------------------
// Live benchmark runner & human-readable formatter
// ---------------------------------------------------------------------------

function runSinglePlannedCase(task: BenchTask, planned: PlannedRun): BenchRunRecord {
  const workDir = materializeTaskWorkspace(task);
  try {
    const started = Date.now();
    const res = spawnSync(planned.argv[0], planned.argv.slice(1), {
      cwd: workDir,
      encoding: "utf8",
      timeout: planned.timeoutMs,
      maxBuffer: 64 * 1024 * 1024,
      env: envWithCurrentNode(),
    });
    const durationMs = Date.now() - started;
    const errCode = (res.error as NodeJS.ErrnoException | undefined)?.code;
    const timedOut = errCode === "ETIMEDOUT";
    const metrics = parsePiJsonStream(res.stdout ?? "");

    const verify = runVerifyCommand(task.verifyCmd, workDir, Math.min(planned.timeoutMs, 30_000));
    const record: BenchRunRecord = {
      taskId: task.id,
      arm: planned.arm,
      passed: verify.passed && !timedOut && !res.error,
      exitCode: res.status,
      timedOut,
      durationMs,
      verifyExitCode: verify.exitCode,
      metrics,
    };
    if (res.error) {
      record.error = res.error.message;
    } else if (res.status !== 0 && res.stderr) {
      record.error = res.stderr.trim().slice(0, 300);
    }
    return record;
  } finally {
    fs.rmSync(workDir, { recursive: true, force: true });
  }
}

function shellQuote(arg: string): string {
  if (/^[A-Za-z0-9_./:=,@+-]+$/.test(arg)) return arg;
  return `'${arg.replace(/'/g, `'\\''`)}'`;
}

function formatUsd(val: number | null): string {
  return val === null ? "n/a (C-1)" : `$${val.toFixed(6)}`;
}

function formatPct(val: number | null): string {
  if (val === null) return "n/a";
  return `${val >= 0 ? "+" : ""}${val.toFixed(2)}%`;
}

export function formatDryRunText(plan: ExecutionPlan): string {
  const lines: string[] = [
    `dgate pi/EDG A/B/C benchmark — DRY RUN (0 LLM calls executed)`,
    `Arms: ${plan.arms.join(", ")} | Tasks: ${plan.taskCount} | Planned runs: ${plan.plannedRunCount}`,
    `Model: ${plan.model ?? "(pi default)"} | via-dg-wrap: ${plan.viaDgWrap} | timeout: ${plan.timeoutMs}ms`,
    `EDG extension: ${plan.edgExtPath} (${plan.edgExtExists ? "found" : "not found"})`,
    "",
  ];
  for (const r of plan.runs) {
    lines.push(`[${r.index + 1}/${plan.plannedRunCount}] task=${r.taskId} arm=${r.arm}`);
    lines.push(`  cmd:    ${r.argv.map(shellQuote).join(" ")}`);
    lines.push(`  verify: ${r.verifyCmd}`);
  }
  return lines.join("\n");
}

export function formatComparisonTable(summary: AbComparisonSummary): string {
  const lines: string[] = [
    "=== Per-Arm Aggregates ===",
    "Arm        | Pass    | All Tokens | Mean Tok | Uncached | Calls | Bypassed | Cost USD",
    "-----------|---------|------------|----------|----------|-------|----------|------------",
  ];
  for (const arm of Object.values(summary.arms)) {
    const passStr = `${arm.successCount}/${arm.taskCount}`;
    lines.push(
      [
        arm.arm.padEnd(10),
        passStr.padEnd(7),
        String(arm.totalAllTokens).padStart(10),
        String(arm.meanAllTokens).padStart(8),
        String(arm.totalUncachedTokens).padStart(8),
        String(arm.totalPaidCalls).padStart(5),
        String(arm.totalBypassedTurns).padStart(8),
        formatUsd(arm.totalCostUsd).padStart(10),
      ].join(" | "),
    );
  }

  const contrastValues = Object.values(summary.contrasts);
  if (contrastValues.length > 0) {
    lines.push("");
    lines.push("=== Paired Contrasts vs baseline (HarnessMinusMinus Substitution Paradox) ===");
    lines.push(
      "Arm        | Paired | ΔSuccess | Tok Saving | Uncached Δ | Call Δ | Verdict",
    );
    lines.push(
      "-----------|--------|----------|------------|------------|--------|------------------",
    );
    for (const c of contrastValues) {
      const pp = `${c.deltaSuccessPp >= 0 ? "+" : ""}${c.deltaSuccessPp.toFixed(2)}pp`;
      const cd = `${c.paidCallDelta >= 0 ? "+" : ""}${c.paidCallDelta}`;
      lines.push(
        [
          c.arm.padEnd(10),
          String(c.pairedTaskCount).padStart(6),
          pp.padStart(8),
          formatPct(c.tokenSavingPct).padStart(10),
          formatPct(c.uncachedTokenSavingPct).padStart(10),
          cd.padStart(6),
          c.paradoxVerdict,
        ].join(" | "),
      );
    }
  }
  return lines.join("\n");
}

// ---------------------------------------------------------------------------
// CLI argument parsing & entrypoint
// ---------------------------------------------------------------------------

const HELP = `Usage: node scripts/bench-pi-edg-ab.ts [options]

Empirically benchmark pi arms (baseline vs codemode vs dg_edg) under
HarnessMinusMinus Substitution Paradox accounting and C-1 cost honesty.

Options:
  --arms <csv>          Comma-separated arms (default: baseline,codemode,dg_edg)
  --suite <path>        Path to JSON benchmark task suite (default: built-in 3-task suite)
  --model <spec>        Optional pi --model <provider/model>
  --pi-bin <path>       pi executable path (default: pi)
  --dg-bin <path>       dg executable path for --via-dg-wrap (default: dg)
  --edg-ext <path>      dg-edg extension path (default: <repo>/scripts/pi-extensions/dg-edg.ts)
  --via-dg-wrap         Wrap pi execution via \`dg wrap --role coder --label bench-<arm>-<taskId> -- ...\`
  --timeout-ms <n>      Per-run timeout in ms (default: 120000)
  --out <path>          Write JSON report (or dry-run plan) to file
  --dry-run             Validate suite and print exact execution plan without running pi
  --json                Emit machine-readable JSON to stdout
  --help, -h            Show this help
`;

function parseArmsCsv(raw: string): BenchArm[] {
  const parts = raw
    .split(",")
    .map((s) => s.trim())
    .filter(Boolean);
  if (parts.length === 0) {
    throw new Error("--arms must specify at least one arm (baseline, codemode, dg_edg)");
  }
  const seen = new Set<BenchArm>();
  const out: BenchArm[] = [];
  for (const part of parts) {
    if (!isBenchArm(part)) {
      throw new Error(
        `Invalid arm "${part}" in --arms (expected one of: ${BENCH_ARMS.join(", ")})`,
      );
    }
    if (!seen.has(part)) {
      seen.add(part);
      out.push(part);
    }
  }
  return out;
}

export function parseCliArgs(argv: readonly string[]): CliOptions {
  const opts: CliOptions = {
    arms: [...BENCH_ARMS],
    suitePath: null,
    model: null,
    piBin: "pi",
    dgBin: "dg",
    edgExtPath: DEFAULT_EDG_EXT_PATH,
    viaDgWrap: false,
    timeoutMs: DEFAULT_TIMEOUT_MS,
    outPath: null,
    dryRun: false,
    json: false,
    help: false,
  };

  const readVal = (flag: string, inline: string | null, idx: number): { val: string; nextIdx: number } => {
    if (inline !== null) return { val: inline, nextIdx: idx };
    const next = argv[idx + 1];
    if (next === undefined) {
      throw new Error(`Missing value for ${flag}`);
    }
    return { val: next, nextIdx: idx + 1 };
  };

  for (let i = 0; i < argv.length; i++) {
    const raw = argv[i];
    if (raw === "--help" || raw === "-h") {
      opts.help = true;
      continue;
    }
    if (raw === "--via-dg-wrap") {
      opts.viaDgWrap = true;
      continue;
    }
    if (raw === "--dry-run") {
      opts.dryRun = true;
      continue;
    }
    if (raw === "--json") {
      opts.json = true;
      continue;
    }

    const eq = raw.indexOf("=");
    const flag = eq >= 0 ? raw.slice(0, eq) : raw;
    const inline = eq >= 0 ? raw.slice(eq + 1) : null;

    if (flag === "--arms") {
      const r = readVal(flag, inline, i);
      i = r.nextIdx;
      opts.arms = parseArmsCsv(r.val);
    } else if (flag === "--suite") {
      const r = readVal(flag, inline, i);
      i = r.nextIdx;
      opts.suitePath = r.val;
    } else if (flag === "--model") {
      const r = readVal(flag, inline, i);
      i = r.nextIdx;
      opts.model = r.val;
    } else if (flag === "--pi-bin") {
      const r = readVal(flag, inline, i);
      i = r.nextIdx;
      opts.piBin = r.val;
    } else if (flag === "--dg-bin") {
      const r = readVal(flag, inline, i);
      i = r.nextIdx;
      opts.dgBin = r.val;
    } else if (flag === "--edg-ext") {
      const r = readVal(flag, inline, i);
      i = r.nextIdx;
      opts.edgExtPath = r.val;
    } else if (flag === "--timeout-ms") {
      const r = readVal(flag, inline, i);
      i = r.nextIdx;
      const n = Number(r.val);
      if (!Number.isInteger(n) || n <= 0) {
        throw new Error(`Invalid --timeout-ms "${r.val}" (expected positive integer)`);
      }
      opts.timeoutMs = n;
    } else if (flag === "--out") {
      const r = readVal(flag, inline, i);
      i = r.nextIdx;
      opts.outPath = r.val;
    } else {
      throw new Error(`Unknown option: ${raw}`);
    }
  }

  return opts;
}

function writeOutFile(outPath: string, payload: unknown): void {
  const abs = path.resolve(outPath);
  fs.mkdirSync(path.dirname(abs), { recursive: true });
  fs.writeFileSync(abs, `${JSON.stringify(payload, null, 2)}\n`, "utf8");
}

function main(argv: readonly string[]): number {
  let opts: CliOptions;
  try {
    opts = parseCliArgs(argv);
  } catch (err) {
    console.error(err instanceof Error ? err.message : String(err));
    console.error("");
    console.error(HELP);
    return 2;
  }

  if (opts.help) {
    console.log(HELP);
    return 0;
  }

  let tasks: BenchTask[];
  try {
    tasks = loadBenchSuite(opts.suitePath);
  } catch (err) {
    console.error(`Failed to load suite: ${err instanceof Error ? err.message : String(err)}`);
    return 2;
  }

  const plan = buildExecutionPlan(tasks, opts);

  if (opts.dryRun) {
    if (opts.outPath) writeOutFile(opts.outPath, plan);
    if (opts.json) {
      console.log(JSON.stringify(plan, null, 2));
    } else {
      console.log(formatDryRunText(plan));
    }
    return 0;
  }

  if (opts.arms.includes("dg_edg") && !plan.edgExtExists) {
    console.error(
      `Missing dg-edg extension at ${plan.edgExtPath}. Pass --edg-ext <path> or omit dg_edg from --arms.`,
    );
    return 2;
  }

  const taskById = new Map<string, BenchTask>(tasks.map((t) => [t.id, t]));
  const records: BenchRunRecord[] = [];
  for (const planned of plan.runs) {
    const task = taskById.get(planned.taskId)!;
    records.push(runSinglePlannedCase(task, planned));
  }

  const summary = summarizeAbComparison(records);
  const report = {
    mode: "live" as const,
    generatedAt: new Date().toISOString(),
    arms: opts.arms,
    model: opts.model,
    viaDgWrap: opts.viaDgWrap,
    timeoutMs: opts.timeoutMs,
    edgExtPath: plan.edgExtPath,
    summary,
    records,
  };

  if (opts.outPath) writeOutFile(opts.outPath, report);

  if (opts.json) {
    console.log(JSON.stringify(report, null, 2));
  } else {
    console.log(formatComparisonTable(summary));
  }
  return 0;
}

function isDirectEntrypoint(): boolean {
  const arg1 = process.argv[1];
  if (!arg1) return false;
  try {
    return fs.realpathSync(SCRIPT_PATH) === fs.realpathSync(path.resolve(arg1));
  } catch {
    return path.resolve(SCRIPT_PATH) === path.resolve(arg1);
  }
}

if (isDirectEntrypoint()) {
  process.exitCode = main(process.argv.slice(2));
}
