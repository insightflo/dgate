// Tests for scripts/bench-pi-edg-ab.ts: arm argv construction, pi JSON stream
// parsing (all 4 token buckets, nested tool calls, EDG cert omitted turns, C-1
// cost honesty), HarnessMinusMinus Substitution Paradox verdicts, dry-run CLI
// planning, and built-in suite non-triviality (starts failing verifyCmd).
// Node.js built-ins only — zero external dependencies.
import { execFileSync } from "node:child_process";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";

import {
  BASE_PI_TOOLS,
  DEFAULT_BENCH_SUITE,
  DEFAULT_EDG_EXT_PATH,
  buildArmArgv,
  computeMetricStats,
  formatComparisonTable,
  materializeTaskWorkspace,
  parseCliArgs,
  parsePiJsonStream,
  runVerifyCommand,
  summarizeAbComparison,
  validateBenchSuite,
} from "../scripts/bench-pi-edg-ab.ts";
import type { BenchRunRecord, PiStreamMetrics } from "../scripts/bench-pi-edg-ab.ts";

const REPO_ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const HARNESS = path.join(REPO_ROOT, "scripts", "bench-pi-edg-ab.ts");

function makeMetrics(overrides: Partial<PiStreamMetrics> = {}): PiStreamMetrics {
  const inputTokens = overrides.inputTokens ?? 1000;
  const outputTokens = overrides.outputTokens ?? 200;
  const cacheReadTokens = overrides.cacheReadTokens ?? 300;
  const cacheWriteTokens = overrides.cacheWriteTokens ?? 100;
  return {
    paidCalls: overrides.paidCalls ?? 2,
    inputTokens,
    outputTokens,
    cacheReadTokens,
    cacheWriteTokens,
    allTokens:
      overrides.allTokens ??
      inputTokens + outputTokens + cacheReadTokens + cacheWriteTokens,
    uncachedTokens: overrides.uncachedTokens ?? inputTokens + outputTokens,
    costUsd: overrides.costUsd === undefined ? 0.01 : overrides.costUsd,
    toolCallsTotal: overrides.toolCallsTotal ?? 3,
    nestedToolCalls: overrides.nestedToolCalls ?? 0,
    edgOmittedTurns: overrides.edgOmittedTurns ?? 0,
    malformedLines: overrides.malformedLines ?? 0,
  };
}

function makeRecord(
  taskId: string,
  arm: "baseline" | "codemode" | "dg_edg",
  passed: boolean,
  metricsOverrides: Partial<PiStreamMetrics> = {},
): BenchRunRecord {
  return {
    taskId,
    arm,
    passed,
    exitCode: 0,
    timedOut: false,
    durationMs: 1200,
    verifyExitCode: passed ? 0 : 1,
    metrics: makeMetrics(metricsOverrides),
  };
}

// ---------------------------------------------------------------------------
// 1. buildArmArgv — baseline, codemode, dg_edg, --model, --via-dg-wrap
// ---------------------------------------------------------------------------

test("buildArmArgv builds exact flags for baseline, codemode, and dg_edg", () => {
  const base = buildArmArgv({ arm: "baseline", prompt: "Fix the bug" });
  assert.deepEqual(base, [
    "pi",
    "-p",
    "Fix the bug",
    "--mode",
    "json",
    "--no-session",
    "--tools",
    BASE_PI_TOOLS,
  ]);

  const code = buildArmArgv({ arm: "codemode", prompt: "Fix the bug" });
  assert.deepEqual(code, [
    "pi",
    "-p",
    "Fix the bug",
    "--mode",
    "json",
    "--no-session",
    "--tools",
    `${BASE_PI_TOOLS},codemode`,
  ]);

  const customExt = path.resolve(REPO_ROOT, "scripts", "pi-extensions", "dg-edg.ts");
  const edg = buildArmArgv({
    arm: "dg_edg",
    prompt: "Fix the bug",
    edgExtPath: customExt,
  });
  assert.deepEqual(edg, [
    "pi",
    "-p",
    "Fix the bug",
    "--mode",
    "json",
    "--no-session",
    "-e",
    customExt,
    "--tools",
    `${BASE_PI_TOOLS},dg_edg_run`,
  ]);

  // Default dg-edg extension path resolves under repo scripts/pi-extensions/dg-edg.ts
  const edgDefault = buildArmArgv({ arm: "dg_edg", prompt: "Fix the bug" });
  const extIdx = edgDefault.indexOf("-e");
  assert.ok(extIdx > 0);
  assert.equal(edgDefault[extIdx + 1], DEFAULT_EDG_EXT_PATH);
});

test("buildArmArgv forwards --model, custom --pi-bin, dash prompt separator, and --via-dg-wrap", () => {
  const wrapped = buildArmArgv({
    arm: "dg_edg",
    prompt: "Solve task",
    taskId: "ts-lru-cache",
    model: "anthropic/claude-sonnet-4-5",
    piBin: "/usr/local/bin/pi",
    dgBin: "/usr/local/bin/dg",
    edgExtPath: "/tmp/custom-dg-edg.ts",
    viaDgWrap: true,
  });

  const sepIdx = wrapped.indexOf("--");
  assert.ok(sepIdx > 0, "expected -- separator for dg wrap");
  const wrapPrefix = wrapped.slice(0, sepIdx);
  const innerPi = wrapped.slice(sepIdx + 1);

  assert.equal(wrapPrefix[0], "/usr/local/bin/dg");
  assert.equal(wrapPrefix[1], "wrap");
  assert.ok(wrapPrefix.includes("--route"));
  assert.ok(wrapPrefix.includes("--tool-class"));
  assert.equal(wrapPrefix[wrapPrefix.indexOf("--role") + 1], "coder");
  assert.equal(wrapPrefix[wrapPrefix.indexOf("--label") + 1], "bench-dg_edg-ts-lru-cache");

  assert.deepEqual(innerPi, [
    "/usr/local/bin/pi",
    "-p",
    "Solve task",
    "--mode",
    "json",
    "--no-session",
    "--model",
    "anthropic/claude-sonnet-4-5",
    "-e",
    path.resolve("/tmp/custom-dg-edg.ts"),
    "--tools",
    `${BASE_PI_TOOLS},dg_edg_run`,
  ]);

  // Dash-prefixed prompt uses `--` separator so pi does not treat prompt as a flag
  const dashPrompt = buildArmArgv({ arm: "baseline", prompt: "- check all files" });
  assert.equal(dashPrompt[dashPrompt.length - 2], "--");
  assert.equal(dashPrompt[dashPrompt.length - 1], "- check all files");
});

// ---------------------------------------------------------------------------
// 2. parsePiJsonStream — 4 token buckets, nested calls, EDG cert, C-1 honesty
// ---------------------------------------------------------------------------

test("parsePiJsonStream sums all 4 token buckets, paidCalls, nestedToolCalls, edgOmittedTurns, and costUsd", () => {
  const ndjson = [
    JSON.stringify({ type: "session", id: "s1", version: 3 }),
    JSON.stringify({
      type: "message_end",
      message: {
        role: "assistant",
        usage: {
          input: 1200,
          output: 300,
          cacheRead: 4000,
          cacheWrite: 500,
          totalTokens: 6000,
          cost: { input: 0.0036, output: 0.0045, cacheRead: 0.0012, cacheWrite: 0.0019, total: 0.0112 },
        },
      },
    }),
    JSON.stringify({
      type: "tool_execution_start",
      toolCallId: "tc_edg_1",
      toolName: "dg_edg_run",
      args: { nodes: [] },
    }),
    JSON.stringify({
      type: "tool_execution_end",
      toolCallId: "tc_edg_1/1",
      parentToolCallId: "tc_edg_1",
      toolName: "read",
      result: { content: [{ type: "text", text: "ok" }] },
      isError: false,
    }),
    JSON.stringify({
      type: "tool_execution_end",
      toolCallId: "tc_edg_1/2",
      parentToolCallId: "tc_edg_1",
      toolName: "edit",
      result: { content: [{ type: "text", text: "ok" }] },
      isError: false,
    }),
    JSON.stringify({
      type: "tool_execution_end",
      toolCallId: "tc_edg_1/3",
      parentToolCallId: "tc_edg_1",
      toolName: "bash",
      result: { content: [{ type: "text", text: "pass" }] },
      isError: false,
    }),
    // Both entry_appended and tool_execution_end carry the same cert — must dedupe, not double-count!
    JSON.stringify({
      type: "entry_appended",
      entry: {
        type: "custom",
        customType: "dgate_edg_cert",
        data: { omittedTurns: 2 },
      },
    }),
    JSON.stringify({
      type: "tool_execution_end",
      toolCallId: "tc_edg_1",
      toolName: "dg_edg_run",
      result: {
        content: [{ type: "text", text: "done" }],
        details: { cert: { omittedTurns: 2 } },
      },
      isError: false,
    }),
    JSON.stringify({
      type: "message_end",
      message: {
        role: "toolResult",
        toolCallId: "tc_edg_1",
        toolName: "dg_edg_run",
        details: { cert: { omittedTurns: 2 } },
      },
    }),
    // turn_end repeats the same assistant message — must NOT double-count!
    JSON.stringify({
      type: "turn_end",
      message: {
        role: "assistant",
        usage: { input: 1200, output: 300, cacheRead: 4000, cacheWrite: 500, cost: { total: 0.0112 } },
      },
      toolResults: [],
    }),
    // Second paid assistant call (snake_case fields also accepted) + second standalone cert
    JSON.stringify({
      type: "message_end",
      message: {
        role: "assistant",
        usage: {
          input_tokens: 800,
          output_tokens: 150,
          cache_read: 2000,
          cache_write: 100,
          cost: { total: 0.0088, totalFromProvider: true },
        },
      },
    }),
    JSON.stringify({
      type: "dgate_edg_cert",
      toolCallId: "tc_edg_2",
      omittedTurns: 3,
    }),
    "not valid json line",
  ].join("\n");

  const m = parsePiJsonStream(ndjson);
  assert.equal(m.paidCalls, 2);
  assert.equal(m.inputTokens, 2000);
  assert.equal(m.outputTokens, 450);
  assert.equal(m.cacheReadTokens, 6000);
  assert.equal(m.cacheWriteTokens, 600);
  assert.equal(m.allTokens, 9050);
  assert.equal(m.uncachedTokens, 2450);
  assert.equal(m.costUsd, 0.02);
  assert.equal(m.toolCallsTotal, 4); // 3 nested + 1 parent dg_edg_run (toolResult deduped)
  assert.equal(m.nestedToolCalls, 3);
  assert.equal(m.edgOmittedTurns, 5); // 2 (deduped across 3 events) + 3
  assert.equal(m.malformedLines, 1);
});

test("parsePiJsonStream enforces strict C-1 honesty (costUsd: null when any paid call lacks cost)", () => {
  // Call 1 has cost, call 2 has no cost field -> overall costUsd MUST be null
  const partialMissing = [
    JSON.stringify({
      type: "message_end",
      message: {
        role: "assistant",
        usage: { input: 500, output: 100, cacheRead: 0, cacheWrite: 0, cost: { total: 0.005 } },
      },
    }),
    JSON.stringify({
      type: "message_end",
      message: {
        role: "assistant",
        usage: { input: 400, output: 80, cacheRead: 100, cacheWrite: 0 },
      },
    }),
  ].join("\n");

  const m1 = parsePiJsonStream(partialMissing);
  assert.equal(m1.paidCalls, 2);
  assert.equal(m1.allTokens, 1180);
  assert.equal(m1.costUsd, null);

  // Unpriced model placeholder: cost.total === 0 without totalFromProvider=true while tokens > 0 -> null
  const unpricedZero = JSON.stringify({
    type: "message_end",
    message: {
      role: "assistant",
      usage: { input: 500, output: 100, cacheRead: 0, cacheWrite: 0, cost: { total: 0 } },
    },
  });
  const m2 = parsePiJsonStream(unpricedZero);
  assert.equal(m2.costUsd, null);

  // Provider-confirmed $0 billing (totalFromProvider: true) is honored as 0
  const providerZero = JSON.stringify({
    type: "message_end",
    message: {
      role: "assistant",
      usage: {
        input: 500,
        output: 100,
        cacheRead: 0,
        cacheWrite: 0,
        cost: { total: 0, totalFromProvider: true },
      },
    },
  });
  const m3 = parsePiJsonStream(providerZero);
  assert.equal(m3.costUsd, 0);
});

// ---------------------------------------------------------------------------
// 3. summarizeAbComparison — all 5 paradoxVerdict classifications + paired math
// ---------------------------------------------------------------------------

test("summarizeAbComparison classifies net_positive, break_even, net_negative, quality_regressed, and insufficient_data", () => {
  // Case A: net_positive (dg_edg saves 30% tokens, same 100% pass) + net_negative (codemode spends +20% tokens -> Substitution Paradox!)
  const resA = summarizeAbComparison([
    makeRecord("t1", "baseline", true, { inputTokens: 6000, outputTokens: 1000, cacheReadTokens: 2000, cacheWriteTokens: 1000, paidCalls: 5, costUsd: 0.05 }),
    makeRecord("t2", "baseline", true, { inputTokens: 6000, outputTokens: 1000, cacheReadTokens: 2000, cacheWriteTokens: 1000, paidCalls: 5, costUsd: 0.05 }),
    makeRecord("t1", "dg_edg", true, { inputTokens: 4000, outputTokens: 800, cacheReadTokens: 1500, cacheWriteTokens: 700, paidCalls: 2, edgOmittedTurns: 3, costUsd: 0.03 }),
    makeRecord("t2", "dg_edg", true, { inputTokens: 4000, outputTokens: 800, cacheReadTokens: 1500, cacheWriteTokens: 700, paidCalls: 2, edgOmittedTurns: 2, costUsd: 0.03 }),
    makeRecord("t1", "codemode", true, { inputTokens: 7500, outputTokens: 1500, cacheReadTokens: 2000, cacheWriteTokens: 1000, paidCalls: 6, nestedToolCalls: 4, costUsd: 0.06 }),
    makeRecord("t2", "codemode", true, { inputTokens: 7500, outputTokens: 1500, cacheReadTokens: 2000, cacheWriteTokens: 1000, paidCalls: 6, nestedToolCalls: 3, costUsd: 0.06 }),
  ]);

  assert.equal(resA.arms.baseline.totalAllTokens, 20000);
  assert.equal(resA.arms.baseline.meanAllTokens, 10000);
  assert.equal(resA.arms.dg_edg.totalBypassedTurns, 5);
  assert.equal(resA.arms.codemode.totalBypassedTurns, 7);

  assert.equal(resA.contrasts.dg_edg.deltaSuccessPp, 0);
  assert.equal(resA.contrasts.dg_edg.tokenSavingPct, 30);
  assert.equal(resA.contrasts.dg_edg.paidCallDelta, -6);
  assert.equal(resA.contrasts.dg_edg.costDeltaUsd, -0.04);
  assert.equal(resA.contrasts.dg_edg.paradoxVerdict, "net_positive");

  assert.equal(resA.contrasts.codemode.deltaSuccessPp, 0);
  assert.equal(resA.contrasts.codemode.tokenSavingPct, -20);
  assert.equal(resA.contrasts.codemode.paradoxVerdict, "net_negative");

  // Case B: break_even (within ±5.0% inclusive)
  const resB = summarizeAbComparison([
    makeRecord("t1", "baseline", true, { inputTokens: 10000, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0 }),
    makeRecord("t1", "codemode", true, { inputTokens: 9700, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0 }),
    makeRecord("t1", "dg_edg", true, { inputTokens: 10500, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0 }),
  ]);
  assert.equal(resB.contrasts.codemode.tokenSavingPct, 3);
  assert.equal(resB.contrasts.codemode.paradoxVerdict, "break_even");
  assert.equal(resB.contrasts.dg_edg.tokenSavingPct, -5);
  assert.equal(resB.contrasts.dg_edg.paradoxVerdict, "break_even");

  // Case C: quality_regressed (CCS §3.2 zero-regret guard — even with huge 50% token savings!)
  const resC = summarizeAbComparison([
    makeRecord("t1", "baseline", true, { inputTokens: 10000, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0 }),
    makeRecord("t2", "baseline", true, { inputTokens: 10000, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0 }),
    makeRecord("t1", "dg_edg", true, { inputTokens: 5000, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0 }),
    makeRecord("t2", "dg_edg", false, { inputTokens: 5000, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0 }),
  ]);
  assert.equal(resC.contrasts.dg_edg.deltaSuccessPp, -50);
  assert.equal(resC.contrasts.dg_edg.tokenSavingPct, 50);
  assert.equal(resC.contrasts.dg_edg.paradoxVerdict, "quality_regressed");

  // Case D: insufficient_data (baseline totalAllTokens === 0 OR no paired baseline tasks)
  const resD1 = summarizeAbComparison([
    makeRecord("t1", "baseline", true, { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0, allTokens: 0 }),
    makeRecord("t1", "codemode", true, { inputTokens: 1000, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0 }),
  ]);
  assert.equal(resD1.contrasts.codemode.paradoxVerdict, "insufficient_data");
  assert.equal(resD1.contrasts.codemode.tokenSavingPct, null);

  const resD2 = summarizeAbComparison([
    makeRecord("t1", "dg_edg", true, { inputTokens: 1000, outputTokens: 0, cacheReadTokens: 0, cacheWriteTokens: 0 }),
  ]);
  assert.equal(resD2.contrasts.dg_edg.pairedTaskCount, 0);
  assert.equal(resD2.contrasts.dg_edg.paradoxVerdict, "insufficient_data");

  // Case E: strict C-1 cost propagation when one record lacks costUsd
  const resE = summarizeAbComparison([
    makeRecord("t1", "baseline", true, { costUsd: 0.02 }),
    makeRecord("t2", "baseline", true, { costUsd: null }),
    makeRecord("t1", "dg_edg", true, { costUsd: 0.01 }),
    makeRecord("t2", "dg_edg", true, { costUsd: 0.01 }),
  ]);
  assert.equal(resE.arms.baseline.totalCostUsd, null);
  assert.equal(resE.arms.dg_edg.totalCostUsd, 0.02);
  assert.equal(resE.contrasts.dg_edg.costDeltaUsd, null);
});

// ---------------------------------------------------------------------------
// 4. CLI --dry-run --json end-to-end (3 arms × 3 default tasks = 9 planned runs)
// ---------------------------------------------------------------------------

test("CLI --dry-run --json exits 0 and plans all 3 arms x 3 default tasks = 9 runs", () => {
  const stdout = execFileSync(
    process.execPath,
    [HARNESS, "--dry-run", "--json"],
    { cwd: REPO_ROOT, encoding: "utf8" },
  );
  const plan = JSON.parse(stdout);
  assert.equal(plan.mode, "dry-run");
  assert.deepEqual(plan.arms, ["baseline", "codemode", "dg_edg"]);
  assert.equal(plan.taskCount, 3);
  assert.equal(plan.plannedRunCount, 9);
  assert.equal(plan.runs.length, 9);

  const seenPairs = new Set<string>();
  for (const run of plan.runs) {
    seenPairs.add(`${run.taskId}::${run.arm}`);
    assert.ok(Array.isArray(run.argv) && run.argv.length > 0);
    assert.equal(run.argv[0], "pi");
    assert.ok(run.argv.includes("--mode"));
    assert.ok(run.argv.includes("json"));
    assert.ok(run.argv.includes("--no-session"));
    if (run.arm === "codemode") {
      assert.ok(run.argv.includes(`${BASE_PI_TOOLS},codemode`));
    } else if (run.arm === "dg_edg") {
      assert.ok(run.argv.includes("-e"));
      assert.ok(run.argv.includes(`${BASE_PI_TOOLS},dg_edg_run`));
    } else {
      assert.ok(run.argv.includes(BASE_PI_TOOLS));
    }
  }
  assert.equal(seenPairs.size, 9);
});

test("CLI --dry-run --via-dg-wrap --model forwards wrap and model flags cleanly", () => {
  const stdout = execFileSync(
    process.execPath,
    [
      HARNESS,
      "--dry-run",
      "--json",
      "--arms",
      "baseline,codemode",
      "--model",
      "deepseek/deepseek-chat",
      "--via-dg-wrap",
    ],
    { cwd: REPO_ROOT, encoding: "utf8" },
  );
  const plan = JSON.parse(stdout);
  assert.equal(plan.plannedRunCount, 6);
  assert.equal(plan.viaDgWrap, true);
  assert.equal(plan.model, "deepseek/deepseek-chat");
  for (const run of plan.runs) {
    assert.equal(run.argv[0], "dg");
    assert.equal(run.argv[1], "wrap");
    assert.ok(run.argv.includes("--model"));
    assert.ok(run.argv.includes("deepseek/deepseek-chat"));
  }
});

test("validateBenchSuite rejects path traversal in setupFiles", () => {
  assert.throws(
    () =>
      validateBenchSuite([
        {
          id: "bad-task",
          title: "Traversal",
          setupFiles: { "../escape.txt": "nope" },
          prompt: "do something",
          verifyCmd: "true",
        },
      ]),
    /escapes workspace/,
  );
});

// ---------------------------------------------------------------------------
// 5. DEFAULT_BENCH_SUITE non-triviality: every task starts with failing verifyCmd
// ---------------------------------------------------------------------------

test("each task in DEFAULT_BENCH_SUITE starts with a failing verifyCmd in an isolated temp dir", () => {
  assert.equal(DEFAULT_BENCH_SUITE.length, 3);
  for (const task of DEFAULT_BENCH_SUITE) {
    const dir = materializeTaskWorkspace(task);
    try {
      const res = runVerifyCommand(task.verifyCmd, dir, 30_000);
      assert.equal(
        res.passed,
        false,
        `expected initial verifyCmd to fail for task "${task.id}", but it passed!\nstdout: ${res.stdout}\nstderr: ${res.stderr}`,
      );
      assert.notEqual(res.exitCode, 0, `expected non-zero exit code for task "${task.id}"`);
      assert.equal(res.timedOut, false, `verifyCmd timed out for task "${task.id}"`);
    } finally {
      fs.rmSync(dir, { recursive: true, force: true });
    }
  }
});

// ---------------------------------------------------------------------------
// 6. Live runner smoke test using a zero-cost local mock pi executable + --out
// ---------------------------------------------------------------------------

test("live runner executes mock pi binary, scores via verifyCmd, aggregates summary, and writes --out", () => {
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "dgate-bench-live-test-"));
  try {
    const mockPi = path.join(tmpRoot, "mock-pi.mjs");
    const suiteFile = path.join(tmpRoot, "suite.json");
    const outFile = path.join(tmpRoot, "report.json");

    // Mock pi script: fixes answer.txt in cwd and emits realistic pi --mode json events
    fs.writeFileSync(
      mockPi,
      [
        `#!${process.execPath}`,
        'import fs from "node:fs";',
        'const toolsArgIdx = process.argv.indexOf("--tools");',
        'const toolsVal = toolsArgIdx >= 0 ? process.argv[toolsArgIdx + 1] : "";',
        'const isCodemode = toolsVal.includes("codemode");',
        'fs.writeFileSync("answer.txt", "42\\n", "utf8");',
        "const usage = isCodemode",
        "  ? { input: 600, output: 150, cacheRead: 200, cacheWrite: 50, cost: { total: 0.004 } }",
        "  : { input: 1200, output: 300, cacheRead: 400, cacheWrite: 100, cost: { total: 0.008 } };",
        'console.log(JSON.stringify({ type: "message_end", message: { role: "assistant", usage } }));',
        "if (isCodemode) {",
        '  console.log(JSON.stringify({ type: "tool_execution_end", toolCallId: "c1/1", parentToolCallId: "c1", toolName: "write", result: { content: [] }, isError: false }));',
        "}",
        'console.log(JSON.stringify({ type: "tool_execution_end", toolCallId: "c1", toolName: isCodemode ? "codemode" : "write", result: { content: [] }, isError: false }));',
        "",
      ].join("\n"),
      { mode: 0o755 },
    );

    fs.writeFileSync(
      suiteFile,
      JSON.stringify([
        {
          id: "mock-fix",
          title: "Write 42 to answer.txt",
          setupFiles: { "answer.txt": "0\n" },
          prompt: "Update answer.txt to 42",
          verifyCmd: `node -e "import('node:fs').then(fs => process.exit(fs.readFileSync('answer.txt','utf8').trim() === '42' ? 0 : 1))"`,
        },
      ]),
      "utf8",
    );

    const stdout = execFileSync(
      process.execPath,
      [
        HARNESS,
        "--arms",
        "baseline,codemode",
        "--suite",
        suiteFile,
        "--pi-bin",
        mockPi,
        "--out",
        outFile,
        "--json",
      ],
      { cwd: REPO_ROOT, encoding: "utf8" },
    );

    const report = JSON.parse(stdout);
    assert.equal(report.mode, "live");
    assert.equal(report.records.length, 2);
    assert.equal(report.summary.arms.baseline.successCount, 1);
    assert.equal(report.summary.arms.codemode.successCount, 1);
    assert.equal(report.summary.contrasts.codemode.tokenSavingPct, 50);
    assert.equal(report.summary.contrasts.codemode.paradoxVerdict, "net_positive");

    assert.ok(fs.existsSync(outFile), "expected --out report file to be created");
    const written = JSON.parse(fs.readFileSync(outFile, "utf8"));
    assert.equal(written.summary.contrasts.codemode.paradoxVerdict, "net_positive");
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});

// ---------------------------------------------------------------------------
// 7. Multi-repeat (--repeats N), concurrency, and 95% t-CI statistics
// ---------------------------------------------------------------------------

test("computeMetricStats computes exact mean, sample SD, and 95% Student-t CI", () => {
  const empty = computeMetricStats([]);
  assert.deepEqual(empty, {
    n: 0,
    mean: 0,
    sd: null,
    ci95Low: null,
    ci95High: null,
    halfWidth95: null,
  });

  const single = computeMetricStats([42.5]);
  assert.deepEqual(single, {
    n: 1,
    mean: 42.5,
    sd: null,
    ci95Low: null,
    ci95High: null,
    halfWidth95: null,
  });

  // [10, 20, 30] -> mean=20, sd=10, df=2 t_0.975=4.3027, hw=4.3027*(10/sqrt(3))≈24.84
  const three = computeMetricStats([10, 20, 30]);
  assert.equal(three.n, 3);
  assert.equal(three.mean, 20);
  assert.equal(three.sd, 10);
  assert.equal(three.halfWidth95, 24.84);
  assert.equal(three.ci95Low, -4.84);
  assert.equal(three.ci95High, 44.84);
});

test("summarizeAbComparison pairs multi-repeat records by (taskId, repeatIndex) and computes 95% CI + per-task breakdown", () => {
  const records: BenchRunRecord[] = [
    // Repeat 0
    { ...makeRecord("t1", "baseline", true, { allTokens: 1000, paidCalls: 8 }), repeatIndex: 0 },
    { ...makeRecord("t1", "dg_edg", true, { allTokens: 700, paidCalls: 5, edgOmittedTurns: 3 }), repeatIndex: 0 },
    { ...makeRecord("t2", "baseline", true, { allTokens: 2000, paidCalls: 10 }), repeatIndex: 0 },
    { ...makeRecord("t2", "dg_edg", true, { allTokens: 1500, paidCalls: 7, edgOmittedTurns: 4 }), repeatIndex: 0 },
    // Repeat 1
    { ...makeRecord("t1", "baseline", true, { allTokens: 1000, paidCalls: 8 }), repeatIndex: 1 },
    { ...makeRecord("t1", "dg_edg", true, { allTokens: 750, paidCalls: 6, edgOmittedTurns: 2 }), repeatIndex: 1 },
    { ...makeRecord("t2", "baseline", true, { allTokens: 2000, paidCalls: 10 }), repeatIndex: 1 },
    { ...makeRecord("t2", "dg_edg", true, { allTokens: 1400, paidCalls: 6, edgOmittedTurns: 5 }), repeatIndex: 1 },
    // Repeat 2
    { ...makeRecord("t1", "baseline", true, { allTokens: 1000, paidCalls: 8 }), repeatIndex: 2 },
    { ...makeRecord("t1", "dg_edg", true, { allTokens: 650, paidCalls: 5, edgOmittedTurns: 3 }), repeatIndex: 2 },
    { ...makeRecord("t2", "baseline", true, { allTokens: 2000, paidCalls: 10 }), repeatIndex: 2 },
    { ...makeRecord("t2", "dg_edg", true, { allTokens: 1450, paidCalls: 6, edgOmittedTurns: 4 }), repeatIndex: 2 },
  ];

  const summary = summarizeAbComparison(records);
  assert.equal(summary.arms.baseline.taskCount, 6);
  assert.equal(summary.arms.baseline.uniqueTaskCount, 2);
  assert.equal(summary.arms.baseline.repeatsPerTask, 3);

  const contrast = summary.contrasts.dg_edg;
  assert.equal(contrast.pairedTaskCount, 6);
  assert.equal(contrast.uniqueTaskCount, 2);
  assert.equal(contrast.deltaSuccessPp, 0);
  assert.equal(contrast.paradoxVerdict, "net_positive");
  assert.equal(contrast.pairedTokenSavingPctStats.n, 6);
  assert.ok((contrast.pairedTokenSavingPctStats.ci95Low ?? 0) > 20);
  assert.equal(contrast.statisticallySignificantSaving, true);
  assert.equal(contrast.suiteTokenSavingPctStats.n, 3);
  assert.equal(contrast.perTask.length, 2);
  assert.equal(contrast.perTask[0].taskId, "t1");
  assert.equal(contrast.perTask[0].pairedRepeats, 3);
  assert.equal(contrast.perTask[0].tokenSavingPct, 30);

  const table = formatComparisonTable(summary);
  assert.match(table, /Pair 95% CI/);
  assert.match(table, /Per-Task Breakdown/);
  assert.match(table, /t1/);
});

test("CLI --repeats 3 --concurrency 2 plans interleaved runs and executes concurrently in deterministic order", () => {
  const opts = parseCliArgs(["--arms", "baseline,dg_edg", "--repeats", "3", "--concurrency", "2"]);
  assert.equal(opts.repeats, 3);
  assert.equal(opts.concurrency, 2);
  assert.throws(() => parseCliArgs(["--repeats", "0"]), /Invalid --repeats/);
  assert.throws(() => parseCliArgs(["--concurrency", "99"]), /Invalid --concurrency/);

  const dryOut = execFileSync(
    process.execPath,
    [HARNESS, "--dry-run", "--json", "--arms", "baseline,dg_edg", "--repeats", "3", "--concurrency", "2"],
    { cwd: REPO_ROOT, encoding: "utf8" },
  );
  const plan = JSON.parse(dryOut);
  assert.equal(plan.repeats, 3);
  assert.equal(plan.concurrency, 2);
  assert.equal(plan.plannedRunCount, 18);
  assert.equal(plan.runs[0].repeatIndex, 0);
  assert.equal(plan.runs[6].repeatIndex, 1);
  assert.equal(plan.runs[12].repeatIndex, 2);

  // Live concurrent mock-pi execution with --repeats 3 --concurrency 2
  const tmpRoot = fs.mkdtempSync(path.join(os.tmpdir(), "dgate-bench-rep-test-"));
  try {
    const mockPi = path.join(tmpRoot, "mock-pi-rep.mjs");
    const suiteFile = path.join(tmpRoot, "suite.json");
    fs.writeFileSync(
      mockPi,
      [
        `#!${process.execPath}`,
        'import fs from "node:fs";',
        'const toolsArgIdx = process.argv.indexOf("--tools");',
        'const toolsVal = toolsArgIdx >= 0 ? process.argv[toolsArgIdx + 1] : "";',
        'const isEdg = toolsVal.includes("dg_edg_run");',
        'fs.writeFileSync("answer.txt", "42\\n", "utf8");',
        "const usage = isEdg",
        "  ? { input: 600, output: 100, cacheRead: 200, cacheWrite: 0 }",
        "  : { input: 1000, output: 200, cacheRead: 400, cacheWrite: 0 };",
        'console.log(JSON.stringify({ type: "message_end", message: { role: "assistant", usage } }));',
        "if (isEdg) {",
        '  console.log(JSON.stringify({ type: "tool_execution_end", toolCallId: "e1", toolName: "dg_edg_run", result: { details: { cert: { omittedTurns: 2 } } }, isError: false }));',
        "}",
        "",
      ].join("\n"),
      { mode: 0o755 },
    );
    fs.writeFileSync(
      suiteFile,
      JSON.stringify([
        {
          id: "mock-fix",
          title: "Write 42 to answer.txt",
          setupFiles: { "answer.txt": "0\n" },
          prompt: "Update answer.txt to 42",
          verifyCmd: `node -e "import('node:fs').then(fs => process.exit(fs.readFileSync('answer.txt','utf8').trim() === '42' ? 0 : 1))"`,
        },
      ]),
      "utf8",
    );

    const liveOut = execFileSync(
      process.execPath,
      [
        HARNESS,
        "--arms",
        "baseline,dg_edg",
        "--suite",
        suiteFile,
        "--pi-bin",
        mockPi,
        "--repeats",
        "3",
        "--concurrency",
        "2",
        "--json",
      ],
      { cwd: REPO_ROOT, encoding: "utf8" },
    );
    const report = JSON.parse(liveOut);
    assert.equal(report.repeats, 3);
    assert.equal(report.concurrency, 2);
    assert.equal(report.records.length, 6);
    assert.deepEqual(
      report.records.map((r: BenchRunRecord) => `${r.arm}#${r.repeatIndex}`),
      ["baseline#0", "dg_edg#0", "baseline#1", "dg_edg#1", "baseline#2", "dg_edg#2"],
    );
    assert.equal(report.summary.contrasts.dg_edg.pairedTaskCount, 3);
    assert.equal(report.summary.contrasts.dg_edg.pairedTokenSavingPctStats.n, 3);
    assert.equal(report.summary.contrasts.dg_edg.tokenSavingPct, 43.75);
    assert.equal(report.summary.contrasts.dg_edg.statisticallySignificantSaving, true);
  } finally {
    fs.rmSync(tmpRoot, { recursive: true, force: true });
  }
});
