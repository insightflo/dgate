// Tests for pi 1.6.0 turn-level declarative EDG extension (`dg-edg.ts`)
// and nested/CCS telemetry collection (`dg-collect.ts`). Node built-ins only.
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import test from "node:test";

import registerEdgExtension, {
  DEFAULT_MAX_HALTS_PER_TASK,
  DEFAULT_MAX_RUNS_PER_TASK,
  MAX_SNIPPET_CHARS,
  computeGraphHash,
  createEdgTaskBudget,
  evaluateGuard,
  executeEdgGraph,
  extractReceipt,
  reachesTools,
  resolveTaskBudgetOptionsFromEnv,
  validateEdgGraph,
  type EdgCertificate,
  type EdgExecutionContext,
  type EdgGraphInput,
} from "../scripts/pi-extensions/dg-edg.ts";
import { buildCollectPayload } from "../scripts/pi-extensions/dg-collect.ts";

function makeTempDir(): string {
  return fs.mkdtempSync(path.join(os.tmpdir(), "dgate-pi-edg-test-"));
}

test("1. valid 3-node chain executes in topological order, computes omittedTurns=2, deterministic graphHash, and appends dgate_edg_cert", async () => {
  const calls: Array<{ name: string; args: unknown }> = [];
  const entries: Array<{ customType: string; data: unknown }> = [];

  const graph: EdgGraphInput = {
    nodes: [
      {
        id: "clippy",
        tool: "bash",
        args: { command: "cargo clippy -- -D warnings" },
        after: ["test"],
        guard: { exitCode: 0, stdoutContains: "test result: ok" },
      },
      {
        id: "edit",
        tool: "edit",
        args: { path: "src/lib.rs", oldText: "a", newText: "b" },
      },
      {
        id: "test",
        tool: "bash",
        args: { command: "cargo test" },
        after: ["edit"],
      },
    ],
  };

  const ctx: EdgExecutionContext = {
    cwd: process.cwd(),
    executeTool: async (name, args) => {
      calls.push({ name, args });
      if (name === "edit") {
        return {
          isError: false,
          result: { content: [{ type: "text", text: "edited src/lib.rs" }] },
        };
      }
      if (name === "bash" && (args as { command: string }).command === "cargo test") {
        return {
          isError: false,
          result: {
            content: [{ type: "text", text: "running 4 tests\ntest result: ok. 4 passed" }],
            structuredContent: {
              exit_code: 0,
              output: "running 4 tests\ntest result: ok. 4 passed",
            },
          },
        };
      }
      return {
        isError: false,
        result: {
          content: [{ type: "text", text: "Finished dev" }],
          structuredContent: { exit_code: 0, output: "Finished dev" },
        },
      };
    },
    appendEntry: (customType, data) => {
      entries.push({ customType, data });
    },
  };

  const res = await executeEdgGraph(graph, ctx);
  assert.equal(res.isError, false);

  const cert = res.details.cert;
  assert.equal(cert.schemaVersion, 1);
  assert.equal(cert.totalNodes, 3);
  assert.equal(cert.executedNodes, 3);
  assert.equal(cert.omittedTurns, 2);
  assert.equal(cert.completed, true);
  assert.equal(cert.haltedAt, undefined);
  assert.equal(cert.receipts.length, 3);
  assert.deepEqual(
    calls.map((c) => c.name),
    ["edit", "bash", "bash"],
  );
  assert.deepEqual(
    cert.receipts.map((r) => r.id),
    ["edit", "test", "clippy"],
  );
  assert.equal(cert.receipts[1].exitCode, 0);
  assert.deepEqual(res.structuredContent, cert);

  // Deterministic canonical SHA-256 hash regardless of key order inside args.
  const permutedHash = computeGraphHash([
    {
      id: "clippy",
      tool: "bash",
      args: { command: "cargo clippy -- -D warnings" },
      after: ["test"],
      guard: { stdoutContains: "test result: ok", exitCode: 0 },
    },
    {
      id: "edit",
      tool: "edit",
      args: { newText: "b", path: "src/lib.rs", oldText: "a" },
    },
    {
      id: "test",
      tool: "bash",
      args: { command: "cargo test" },
      after: ["edit"],
    },
  ]);
  assert.match(cert.graphHash, /^[0-9a-f]{16}$/);
  assert.equal(cert.graphHash, permutedHash);

  // Appended CCS certificate entry.
  assert.equal(entries.length, 1);
  assert.equal(entries[0].customType, "dgate_edg_cert");
  assert.deepEqual(entries[0].data, cert);
});

test("2. cycle detection (a -> b -> a and self-cycle) fails closed with 0 tool calls", async () => {
  let called = 0;
  const ctx: EdgExecutionContext = {
    executeTool: async () => {
      called += 1;
      return { isError: false, result: { content: [] } };
    },
  };

  const twoCycle = await executeEdgGraph(
    {
      nodes: [
        { id: "a", tool: "read", args: { path: "a.txt" }, after: ["b"] },
        { id: "b", tool: "read", args: { path: "b.txt" }, after: ["a"] },
      ],
    },
    ctx,
  );
  assert.equal(twoCycle.isError, true);
  assert.equal(twoCycle.details.cert.completed, false);
  assert.equal(twoCycle.details.cert.executedNodes, 0);
  assert.equal(twoCycle.details.cert.omittedTurns, 0);
  assert.match(twoCycle.details.cert.haltReason ?? "", /cycle/i);
  assert.equal(called, 0);

  const selfCycle = validateEdgGraph({
    nodes: [{ id: "self", tool: "ls", args: {}, after: ["self"] }],
  });
  assert.equal(selfCycle.ok, false);
  assert.match(selfCycle.error, /cycle/i);
});

test("3. missing predecessor, duplicate IDs, >6 nodes, empty nodes, and disallowed tools fail closed", async () => {
  let called = 0;
  const ctx: EdgExecutionContext = {
    executeTool: async () => {
      called += 1;
      return { isError: false, result: { content: [] } };
    },
  };

  const missingPred = await executeEdgGraph(
    {
      nodes: [{ id: "n1", tool: "read", args: { path: "x" }, after: ["nope"] }],
    },
    ctx,
  );
  assert.equal(missingPred.isError, true);
  assert.match(missingPred.details.cert.haltReason ?? "", /unknown predecessor/i);

  const dupIds = validateEdgGraph({
    nodes: [
      { id: "dup", tool: "ls", args: {} },
      { id: "dup", tool: "ls", args: {} },
    ],
  });
  assert.equal(dupIds.ok, false);
  assert.match(dupIds.error, /duplicate/i);

  const tooMany = validateEdgGraph({
    nodes: Array.from({ length: 7 }, (_, i) => ({
      id: `n${i + 1}`,
      tool: "ls",
      args: {},
    })),
  });
  assert.equal(tooMany.ok, false);
  assert.match(tooMany.error, /exceeds maximum/i);

  const empty = validateEdgGraph({ nodes: [] });
  assert.equal(empty.ok, false);

  const recursiveTool = validateEdgGraph({
    nodes: [{ id: "n1", tool: "dg_edg_run", args: { nodes: [] } }],
  });
  assert.equal(recursiveTool.ok, false);
  assert.match(recursiveTool.error, /disallowed tool/i);

  const codemodeTool = validateEdgGraph({
    nodes: [{ id: "n1", tool: "codemode", args: { code: "1+1" } }],
  });
  assert.equal(codemodeTool.ok, false);
  assert.match(codemodeTool.error, /disallowed tool/i);

  const invalidId = validateEdgGraph({
    nodes: [{ id: "bad id!", tool: "ls", args: {} }],
  });
  assert.equal(invalidId.ok, false);

  assert.equal(called, 0);
});

test("4. literal-argument closure rejects EDG placeholders/refs while allowing legitimate source code syntax", () => {
  const rejectedInputs = [
    {
      nodes: [
        { id: "n1", tool: "bash", args: { command: "echo hi" } },
        { id: "n2", tool: "write", args: { path: "out.txt", content: { $fromNode: "n1" } }, after: ["n1"] },
      ],
    },
    {
      nodes: [
        { id: "n1", tool: "bash", args: { command: "echo hi" } },
        { id: "n2", tool: "bash", args: { command: "echo {{edg:n1.stdout}}" }, after: ["n1"] },
      ],
    },
    {
      nodes: [
        { id: "n1", tool: "bash", args: { command: "echo hi" } },
        { id: "n2", tool: "bash", args: { command: "echo ${nodes.n1.stdout}" }, after: ["n1"] },
      ],
    },
    {
      nodes: [
        { id: "n1", tool: "bash", args: { command: "echo $EDG_RESULT" } },
      ],
    },
    {
      nodes: [
        { id: "n1", tool: "bash", args: { command: "echo $PREV_STDOUT" } },
      ],
    },
    {
      nodes: [
        { id: "n1", tool: "write", args: { path: "a.txt", content: "<output_of_n1>" } },
      ],
    },
    {
      nodes: [
        { id: "n1", tool: "write", args: { path: "a.txt", nested: [{ $ref: "nodes.n0.stdout" }] } },
      ],
    },
  ];

  for (const candidate of rejectedInputs) {
    const res = validateEdgGraph(candidate);
    assert.equal(res.ok, false, `expected closure rejection for ${JSON.stringify(candidate)}`);
    assert.match(res.error, /closure/i);
  }

  // Legitimate JS/TS template literals, shell vars, Mustache templates, Rust macros MUST be allowed.
  const legitimate = validateEdgGraph({
    nodes: [
      {
        id: "w1",
        tool: "write",
        args: {
          path: "src/app.ts",
          content: "const greeting = `hello ${foo} and ${user.name}`;\nconst tpl = '{{title}}';\n",
        },
      },
      {
        id: "e1",
        tool: "edit",
        args: {
          path: "src/main.rs",
          oldText: 'println!("{}", x);',
          newText: 'println!("val=${foo} {}", x);',
        },
        after: ["w1"],
      },
      {
        id: "b1",
        tool: "bash",
        args: { command: 'echo "${HOME}/${USER}"' },
        after: ["e1"],
      },
    ],
  });
  assert.equal(legitimate.ok, true);
});

test("5. guard exitCode=0 halts node 3 cleanly when bash returns exit_code=1 via structuredContent", async () => {
  const executed: string[] = [];

  const graph: EdgGraphInput = {
    nodes: [
      { id: "n1", tool: "edit", args: { path: "a.rs", oldText: "1", newText: "2" } },
      { id: "n2", tool: "bash", args: { command: "cargo test" }, after: ["n1"] },
      {
        id: "n3",
        tool: "bash",
        args: { command: "cargo clippy" },
        after: ["n2"],
        guard: { exitCode: 0 },
      },
    ],
  };

  const res = await executeEdgGraph(graph, {
    executeTool: async (name, args) => {
      executed.push(`${name}:${JSON.stringify(args)}`);
      if (name === "edit") {
        return { isError: false, result: { content: [{ type: "text", text: "ok" }] } };
      }
      // Bash exits 1 via structuredContent without hard tool error flag
      return {
        isError: false,
        result: {
          content: [{ type: "text", text: "1 test failed" }],
          structuredContent: { exit_code: 1, output: "1 test failed" },
        },
      };
    },
  });

  const cert = res.details.cert;
  assert.equal(res.isError, true);
  assert.equal(cert.completed, false);
  assert.equal(cert.executedNodes, 2);
  assert.equal(cert.haltedAt, "n3");
  assert.equal(cert.omittedTurns, 1);
  assert.match(cert.haltReason ?? "", /guard_exit_code.*expected 0.*got 1/);
  assert.equal(executed.length, 2);
  assert.equal(cert.receipts[1].exitCode, 1);

  // Also verify flat structuredContent.exitCode extraction compatibility.
  const flatReceipt = extractReceipt({
    isError: false,
    structuredContent: { exitCode: 42, stdout: "flat out" },
  });
  assert.equal(flatReceipt.exitCode, 42);
  assert.equal(flatReceipt.stdout, "flat out");
  assert.equal(flatReceipt.isError, false);
});

test("6. stdoutContains, stdoutNotContains, fileExists (including cwd traversal rejection), and requireOk guards", () => {
  const tmp = makeTempDir();
  try {
    const insideFile = path.join(tmp, "ok.txt");
    fs.writeFileSync(insideFile, "present", "utf8");

    const preds = [
      { id: "n1", tool: "bash", isError: false, exitCode: 0, stdout: "build succeeded: 0 warnings" },
    ];

    // stdoutContains pass & fail
    assert.equal(evaluateGuard({ stdoutContains: "build succeeded" }, preds, tmp).passed, true);
    const missingText = evaluateGuard({ stdoutContains: "DEPLOY_OK" }, preds, tmp);
    assert.equal(missingText.passed, false);
    assert.match(missingText.reason ?? "", /guard_stdout_contains/);

    // stdoutNotContains pass & fail
    assert.equal(evaluateGuard({ stdoutNotContains: "FATAL" }, preds, tmp).passed, true);
    const forbiddenText = evaluateGuard({ stdoutNotContains: "0 warnings" }, preds, tmp);
    assert.equal(forbiddenText.passed, false);
    assert.match(forbiddenText.reason ?? "", /guard_stdout_not_contains/);

    // fileExists pass, missing, and path-traversal rejection
    assert.equal(evaluateGuard({ fileExists: "ok.txt" }, preds, tmp).passed, true);
    const missingFile = evaluateGuard({ fileExists: "nope.txt" }, preds, tmp);
    assert.equal(missingFile.passed, false);
    assert.match(missingFile.reason ?? "", /guard_file_exists.*missing/);

    const escapeFile = evaluateGuard({ fileExists: "../etc/passwd" }, preds, tmp);
    assert.equal(escapeFile.passed, false);
    assert.match(escapeFile.reason ?? "", /escapes cwd/);

    // requireOk default true vs explicit false
    const errPreds = [{ id: "n1", tool: "bash", isError: true, exitCode: 1, stdout: "boom" }];
    assert.equal(evaluateGuard(undefined, errPreds, tmp).passed, false);
    assert.equal(evaluateGuard({ requireOk: false, exitCode: 1 }, errPreds, tmp).passed, true);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test("7. tool execution error (isError: true) halts immediately without running dependents and bounds snippet length", async () => {
  const calledIds: string[] = [];
  const hugeStdout = "x".repeat(MAX_SNIPPET_CHARS + 900);

  const graph: EdgGraphInput = {
    nodes: [
      { id: "n1", tool: "bash", args: { command: "echo big" } },
      { id: "n2", tool: "edit", args: { path: "missing.rs", oldText: "a", newText: "b" }, after: ["n1"] },
      { id: "n3", tool: "bash", args: { command: "cargo test" }, after: ["n2"] },
    ],
  };

  const res = await executeEdgGraph(graph, {
    executeTool: async (name) => {
      calledIds.push(name);
      if (name === "bash") {
        return {
          isError: false,
          result: { content: [{ type: "text", text: hugeStdout }] },
        };
      }
      return {
        isError: true,
        result: { content: [{ type: "text", text: "ENOENT: missing.rs" }], isError: true },
      };
    },
  });

  const cert = res.details.cert;
  assert.equal(res.isError, true);
  assert.equal(cert.completed, false);
  assert.equal(cert.executedNodes, 2);
  assert.equal(cert.omittedTurns, 1);
  assert.equal(cert.haltedAt, "n2");
  assert.equal(cert.haltReason, "tool_error");
  assert.deepEqual(calledIds, ["bash", "edit"]);
  assert.ok(cert.receipts[0].snippet.length <= MAX_SNIPPET_CHARS);
  assert.match(cert.receipts[0].snippet, /\[truncated\]$/);

  // Pre-aborted signal halts before executing node 1.
  const ac = new AbortController();
  ac.abort();
  let abortedCalls = 0;
  const abortedRes = await executeEdgGraph(
    { nodes: [{ id: "only", tool: "ls", args: {} }] },
    {
      signal: ac.signal,
      executeTool: async () => {
        abortedCalls += 1;
        return { isError: false, result: { content: [] } };
      },
    },
  );
  assert.equal(abortedCalls, 0);
  assert.equal(abortedRes.details.cert.haltedAt, "only");
  assert.equal(abortedRes.details.cert.haltReason, "aborted");
});

test("8. reachesTools returns exact unique underlying allowed tool names", () => {
  assert.deepEqual(
    reachesTools({
      nodes: [
        { id: "n1", tool: "edit", args: {} },
        { id: "n2", tool: "bash", args: {} },
        { id: "n3", tool: "bash", args: {} },
        { id: "n4", tool: "read", args: {} },
        { id: "n5", tool: "dg_edg_run", args: {} },
      ],
    }),
    ["edit", "bash", "read"],
  );
  assert.deepEqual(reachesTools({}), []);
  assert.deepEqual(reachesTools({ nodes: "not-an-array" }), []);
});

test("9. dg_edg_run registers with defaultActive: false and wires pi.appendEntry + ctx.executeTool", async () => {
  const registered: Array<Record<string, unknown>> = [];
  const appended: Array<{ customType: string; data: unknown }> = [];

  registerEdgExtension({
    registerTool: (tool) => {
      registered.push(tool as unknown as Record<string, unknown>);
    },
    appendEntry: (customType, data) => {
      appended.push({ customType, data });
    },
  });

  assert.equal(registered.length, 1);
  const def = registered[0];
  assert.equal(def.name, "dg_edg_run");
  assert.equal(def.defaultActive, false);
  assert.equal(typeof def.reachesTools, "function");
  assert.equal(typeof def.execute, "function");
  assert.equal((def.parameters as { type: string }).type, "object");

  const execFn = def.execute as (
    id: string,
    params: Record<string, unknown>,
    signal: AbortSignal | undefined,
    onUpdate: unknown,
    ctx: { cwd?: string; executeTool: (n: string, a: unknown) => Promise<unknown> },
  ) => Promise<{ isError: boolean; details: { cert: EdgCertificate } }>;

  const out = await execFn(
    "tc_1",
    {
      nodes: [
        { id: "r1", tool: "read", args: { path: "README.md" } },
        { id: "b1", tool: "bash", args: { command: "true" }, after: ["r1"] },
      ],
    },
    undefined,
    undefined,
    {
      cwd: process.cwd(),
      executeTool: async () => ({
        isError: false,
        result: { content: [{ type: "text", text: "ok" }], structuredContent: { exit_code: 0, output: "ok" } },
      }),
    },
  );

  assert.equal(out.isError, false);
  assert.equal(out.details.cert.omittedTurns, 1);
  assert.equal(appended.length, 1);
  assert.equal(appended[0].customType, "dgate_edg_cert");
});

test("10. dg-collect buildCollectPayload tags parentToolCallId + isNested for nested calls, omits for top-level, and attaches edgCert on dg_edg_run", () => {
  const topLevel = buildCollectPayload(
    {
      toolCallId: "tc_top",
      toolName: "read",
      input: { path: "Cargo.toml" },
      isError: false,
    },
    "/tmp/repo",
    false,
  );
  assert.equal(topLevel.toolCall.id, "tc_top");
  assert.equal(topLevel.toolCall.name, "read");
  assert.equal(topLevel.cwd, "/tmp/repo");
  assert.equal(topLevel.isRetry, false);
  assert.equal("parentToolCallId" in topLevel, false);
  assert.equal("isNested" in topLevel, false);
  assert.equal("edgCert" in topLevel, false);

  const nested = buildCollectPayload(
    {
      toolCallId: "tc_edg/1",
      parentToolCallId: "tc_edg",
      toolName: "bash",
      input: { command: "cargo test" },
      isError: false,
    },
    "/tmp/repo",
    false,
  );
  assert.equal(nested.parentToolCallId, "tc_edg");
  assert.equal(nested.isNested, true);
  assert.equal("edgCert" in nested, false);

  const edgRun = buildCollectPayload(
    {
      toolCallId: "tc_edg",
      toolName: "dg_edg_run",
      input: { nodes: [] },
      isError: false,
      details: {
        cert: {
          schemaVersion: 1,
          graphHash: "0123456789abcdef",
          totalNodes: 3,
          executedNodes: 3,
          omittedTurns: 2,
          completed: true,
          durationMs: 42,
          receipts: [],
        },
      },
    },
    "/tmp/repo",
    false,
  );
  assert.equal("parentToolCallId" in edgRun, false);
  assert.equal("isNested" in edgRun, false);
  assert.deepEqual(edgRun.edgCert, {
    graphHash: "0123456789abcdef",
    totalNodes: 3,
    executedNodes: 3,
    omittedTurns: 2,
    completed: true,
  });

  // Non-dg_edg_run tool with similar details must NOT attach edgCert.
  const otherTool = buildCollectPayload(
    {
      toolCallId: "tc_other",
      toolName: "bash",
      input: { command: "echo hi" },
      isError: true,
      content: [{ type: "text", text: "permission denied" }],
      details: { cert: { omittedTurns: 9 } },
    },
    "/tmp/repo",
    true,
  );
  assert.equal("edgCert" in otherTool, false);
  assert.equal(otherTool.isRetry, true);
  assert.equal(otherTool.error, "permission denied");
});

test("11. maxWallMs clamps into [1000, 120000], rejects non-finite, and throwing appendEntry is fail-open", async () => {
  const minVal = validateEdgGraph({
    nodes: [{ id: "n1", tool: "ls", args: {} }],
    maxWallMs: 50,
  });
  assert.equal(minVal.ok, true);
  if (minVal.ok) assert.equal(minVal.maxWallMs, 1000);

  const maxVal = validateEdgGraph({
    nodes: [{ id: "n1", tool: "ls", args: {} }],
    maxWallMs: 999_999,
  });
  assert.equal(maxVal.ok, true);
  if (maxVal.ok) assert.equal(maxVal.maxWallMs, 120_000);

  const defVal = validateEdgGraph({
    nodes: [{ id: "n1", tool: "ls", args: {} }],
  });
  assert.equal(defVal.ok, true);
  if (defVal.ok) assert.equal(defVal.maxWallMs, 60_000);

  const badVal = validateEdgGraph({
    nodes: [{ id: "n1", tool: "ls", args: {} }],
    maxWallMs: Number.NaN,
  });
  assert.equal(badVal.ok, false);

  const res = await executeEdgGraph(
    { nodes: [{ id: "n1", tool: "ls", args: {} }] },
    {
      executeTool: async () => ({ isError: false, result: { content: [{ type: "text", text: "ok" }] } }),
      appendEntry: () => {
        throw new Error("disk full");
      },
    },
  );
  assert.equal(res.isError, false);
  assert.equal(res.details.cert.completed, true);
});

test("12. taskBudget enforces maxRunsPerTask, emits proactive budgetNotice on final allowed batch, and rejects excess calls fail-closed", async () => {
  const budget = createEdgTaskBudget({ maxRunsPerTask: 2, maxHaltsPerTask: 2 });
  let toolExecs = 0;
  const okExec = async () => {
    toolExecs += 1;
    return { isError: false, result: { content: [{ type: "text", text: "ok" }] } };
  };

  const g1: EdgGraphInput = {
    nodes: [
      { id: "r1", tool: "read", args: { path: "a.ts" } },
      { id: "r2", tool: "read", args: { path: "b.ts" } },
    ],
  };
  const r1 = await executeEdgGraph(g1, { executeTool: okExec, taskBudget: budget });
  assert.equal(r1.isError, false);
  assert.equal(budget.runs, 1);
  assert.equal(budget.halts, 0);
  assert.equal(r1.content[0].text.includes("budgetNotice:"), false);

  const g2: EdgGraphInput = {
    nodes: [
      { id: "e1", tool: "edit", args: { path: "a.ts", oldText: "x", newText: "y" } },
      { id: "t1", tool: "bash", args: { command: "node --test" }, after: ["e1"] },
    ],
  };
  const r2 = await executeEdgGraph(g2, { executeTool: okExec, taskBudget: budget });
  assert.equal(r2.isError, false);
  assert.equal(budget.runs, 2);
  assert.match(r2.content[0].text, /budgetNotice:.*batch cap reached \(2\/2\)/);

  const execsBeforeCap = toolExecs;
  const r3 = await executeEdgGraph(g2, { executeTool: okExec, taskBudget: budget });
  assert.equal(r3.isError, true);
  assert.equal(toolExecs, execsBeforeCap, "refused call must not execute any underlying tool");
  assert.equal(r3.details.cert.haltedAt, "__budget__");
  assert.equal(r3.details.cert.executedNodes, 0);
  assert.equal(r3.details.cert.omittedTurns, 0);
  assert.match(r3.details.cert.haltReason ?? "", /task_batch_cap_exceeded/);
});

test("13. taskBudget blocks duplicate halted DAG retry and enforces maxHaltsPerTask", async () => {
  const budget = createEdgTaskBudget({ maxRunsPerTask: 5, maxHaltsPerTask: 2 });
  let toolExecs = 0;
  const failExec = async () => {
    toolExecs += 1;
    return {
      isError: true,
      result: {
        content: [{ type: "text", text: "test failed" }],
        structuredContent: { exit_code: 1, output: "test failed" },
      },
    };
  };

  const g1: EdgGraphInput = {
    nodes: [{ id: "t1", tool: "bash", args: { command: "node --test" } }],
  };
  const firstFail = await executeEdgGraph(g1, { executeTool: failExec, taskBudget: budget });
  assert.equal(firstFail.isError, true);
  assert.equal(budget.halts, 1);

  // Retrying the exact same halted graph must be blocked immediately.
  const execsAfterFirst = toolExecs;
  const dupRetry = await executeEdgGraph(g1, { executeTool: failExec, taskBudget: budget });
  assert.equal(dupRetry.isError, true);
  assert.equal(toolExecs, execsAfterFirst);
  assert.equal(dupRetry.details.cert.haltedAt, "__budget__");
  assert.match(dupRetry.details.cert.haltReason ?? "", /duplicate_halted_graph/);

  // A distinct second failing graph triggers maxHaltsPerTask (2/2) with proactive notice.
  const g2: EdgGraphInput = {
    nodes: [{ id: "t2", tool: "bash", args: { command: "node scripts/smoke.ts" } }],
  };
  const secondFail = await executeEdgGraph(g2, { executeTool: failExec, taskBudget: budget });
  assert.equal(secondFail.isError, true);
  assert.equal(budget.halts, 2);
  assert.match(secondFail.content[0].text, /budgetNotice:.*halt cap reached \(2\/2\)/);

  // Any 3rd graph (even distinct) is rejected due to halt cap.
  const execsAfterSecond = toolExecs;
  const g3: EdgGraphInput = {
    nodes: [{ id: "r1", tool: "ls", args: {} }],
  };
  const thirdBlocked = await executeEdgGraph(g3, { executeTool: failExec, taskBudget: budget });
  assert.equal(thirdBlocked.isError, true);
  assert.equal(toolExecs, execsAfterSecond);
  assert.equal(thirdBlocked.details.cert.haltedAt, "__budget__");
  assert.match(thirdBlocked.details.cert.haltReason ?? "", /task_halt_cap_exceeded/);
});

test("14. registerEdgExtension wires per-task budget reset on before_agent_start and resolves env overrides", async () => {
  assert.deepEqual(resolveTaskBudgetOptionsFromEnv({}), {
    maxRunsPerTask: DEFAULT_MAX_RUNS_PER_TASK,
    maxHaltsPerTask: DEFAULT_MAX_HALTS_PER_TASK,
  });
  assert.deepEqual(
    resolveTaskBudgetOptionsFromEnv({
      DG_EDG_MAX_RUNS_PER_TASK: "5",
      DG_EDG_MAX_HALTS_PER_TASK: "0",
    }),
    { maxRunsPerTask: 5, maxHaltsPerTask: 0 },
  );
  assert.deepEqual(
    resolveTaskBudgetOptionsFromEnv({
      DG_EDG_MAX_RUNS_PER_TASK: "-1",
      DG_EDG_MAX_HALTS_PER_TASK: "nope",
    }),
    { maxRunsPerTask: DEFAULT_MAX_RUNS_PER_TASK, maxHaltsPerTask: DEFAULT_MAX_HALTS_PER_TASK },
  );

  const handlers = new Map<string, Array<() => void>>();
  let registeredTool: Record<string, unknown> | undefined;
  registerEdgExtension({
    registerTool: (tool) => {
      registeredTool = tool as unknown as Record<string, unknown>;
    },
    on: (event, handler) => {
      const list = handlers.get(event) ?? [];
      list.push(handler as () => void);
      handlers.set(event, list);
    },
  });

  assert.ok(registeredTool);
  const guidelines = registeredTool.promptGuidelines as string[];
  assert.ok(
    guidelines.some((g) => /small single-file/i.test(g)),
    "promptGuidelines should instruct skipping tiny single-file fixes",
  );
  assert.ok(
    guidelines.some((g) => /2-3 batches/i.test(g)),
    "promptGuidelines should document the 2-3 batch task cap",
  );

  const execFn = registeredTool.execute as (
    id: string,
    params: Record<string, unknown>,
    signal: AbortSignal | undefined,
    onUpdate: unknown,
    ctx: { cwd?: string; executeTool: (n: string, a: unknown) => Promise<unknown> },
  ) => Promise<{ isError: boolean; details: { cert: EdgCertificate } }>;

  const okCtx = {
    cwd: process.cwd(),
    executeTool: async () => ({ isError: false, result: { content: [{ type: "text", text: "ok" }] } }),
  };

  for (let i = 0; i < DEFAULT_MAX_RUNS_PER_TASK; i++) {
    const res = await execFn(`tc_${i}`, { nodes: [{ id: `n${i}`, tool: "ls", args: {} }] }, undefined, undefined, okCtx);
    assert.equal(res.isError, false);
  }
  const capped = await execFn("tc_cap", { nodes: [{ id: "ncap", tool: "ls", args: {} }] }, undefined, undefined, okCtx);
  assert.equal(capped.isError, true);
  assert.equal(capped.details.cert.haltedAt, "__budget__");

  // Firing before_agent_start resets budget for the next task.
  for (const h of handlers.get("before_agent_start") ?? []) h();
  const fresh = await execFn("tc_fresh", { nodes: [{ id: "nfresh", tool: "ls", args: {} }] }, undefined, undefined, okCtx);
  assert.equal(fresh.isError, false);
  assert.equal(fresh.details.cert.completed, true);
});
