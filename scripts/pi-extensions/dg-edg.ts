/**
 * dg-edg — pi 1.6.0 turn-level declarative Execution Dependency Graph (EDG) extension.
 *
 * Executes a bounded (1..=6 node) declarative DAG of literal-argument tool calls inside
 * a single model turn via `ExtensionToolContext.executeTool()`, preserving pi's hooks,
 * permissions, and nested-call telemetry while emitting a compact CCS omission certificate
 * (`dgate_edg_cert`) recording omitted LLM round-trips.
 *
 * Design invariants (HarnessMinusMinus Appendix D.2):
 * - Opt-in only (`defaultActive: false`): enabled explicitly for coder workers via
 *   `--tools +dg_edg_run` so read-only workers never receive it accidentally.
 * - Fail-closed validation: rejects empty/>6 graphs, cycles, missing predecessors,
 *   unknown/recursive tools (`dg_edg_run`, `codemode`), and cross-node output interpolation.
 * - Literal-argument closure: rejects explicit EDG placeholder syntax (`{{edg:...}}`,
 *   `${nodes...}`, `${edg...}`, `$EDG_RESULT`, `$PREV_STDOUT`, `<output_of_...>`, or
 *   reference objects with `$fromNode`/`$ref`/`$nodeOutput`/`$edgRef`), while preserving
 *   legitimate source-code syntax such as JS/TS `${foo}` or template `{{var}}` in `edit`/`write`.
 * - Zero external dependencies: pure Node built-ins + plain JSON Schema.
 */
import { createHash } from "node:crypto";
import fs from "node:fs";
import path from "node:path";

export const ALLOWED_EDG_TOOLS = [
  "read",
  "edit",
  "write",
  "bash",
  "grep",
  "find",
  "ls",
] as const;

export type EdgToolName = (typeof ALLOWED_EDG_TOOLS)[number];

const ALLOWED_EDG_TOOLS_SET: ReadonlySet<string> = new Set(ALLOWED_EDG_TOOLS);
const NODE_ID_RE = /^[a-zA-Z0-9_-]{1,32}$/;

export const MAX_EDG_NODES = 6;
export const MIN_WALL_MS = 1_000;
export const MAX_WALL_MS = 120_000;
export const DEFAULT_WALL_MS = 60_000;
export const MAX_SNIPPET_CHARS = 1_500;
export const DEFAULT_MAX_RUNS_PER_TASK = 3;
export const DEFAULT_MAX_HALTS_PER_TASK = 2;
const MAX_ARGS_DEPTH = 32;

const ALLOWED_GUARD_KEYS: ReadonlySet<string> = new Set([
  "requireOk",
  "exitCode",
  "stdoutContains",
  "stdoutNotContains",
  "fileExists",
]);

const FORBIDDEN_REF_KEYS: ReadonlySet<string> = new Set([
  "$fromNode",
  "$ref",
  "$nodeOutput",
  "$edgRef",
]);

/**
 * Explicit cross-node interpolation markers forbidden by literal-argument closure.
 * Intentionally narrow so legitimate source code inside `edit`/`write` (e.g. JS `${foo}`,
 * shell `${VAR}`, or Mustache `{{title}}`) never triggers false positives.
 */
const FORBIDDEN_INTERPOLATION_PATTERNS: readonly RegExp[] = [
  /\{\{\s*edg:[^}]+\}\}/i,
  /\$\{\s*nodes\.[a-zA-Z0-9_-]+(?:\.[a-zA-Z0-9_.-]+)?\s*\}/,
  /\$\{\s*edg\.[a-zA-Z0-9_.-]+\s*\}/i,
  /\$EDG_RESULT\b/,
  /\$PREV_STDOUT\b/,
  /<output_of_[a-zA-Z0-9_-]+>/i,
];

export interface EdgGuard {
  requireOk?: boolean;
  exitCode?: number;
  stdoutContains?: string;
  stdoutNotContains?: string;
  fileExists?: string;
}

export interface EdgNode {
  id: string;
  tool: EdgToolName;
  args: Record<string, unknown>;
  after?: string[];
  guard?: EdgGuard;
}

export interface EdgGraphInput {
  nodes: EdgNode[];
  maxWallMs?: number;
}

export interface ExtractedReceipt {
  isError: boolean;
  exitCode?: number;
  stdout: string;
}

export interface GuardReceiptInput {
  id?: string;
  tool?: string;
  isError: boolean;
  exitCode?: number;
  stdout?: string;
  snippet?: string;
}

export interface EdgNodeReceipt {
  id: string;
  tool: string;
  isError: boolean;
  exitCode?: number;
  durationMs: number;
  snippet: string;
}

export interface EdgCertificate {
  schemaVersion: 1;
  graphHash: string;
  totalNodes: number;
  executedNodes: number;
  omittedTurns: number;
  completed: boolean;
  haltedAt?: string;
  haltReason?: string;
  durationMs: number;
  receipts: EdgNodeReceipt[];
}

export type EdgValidationResult =
  | { ok: true; order: EdgNode[]; maxWallMs: number }
  | { ok: false; error: string };

export interface GuardEvaluationResult {
  passed: boolean;
  reason?: string;
}

export type EdgBudgetRejectionCode =
  | "task_batch_cap_exceeded"
  | "task_halt_cap_exceeded"
  | "duplicate_halted_graph";

export interface EdgTaskBudgetOptions {
  /** Max `dg_edg_run` invocations allowed per task (0 = unlimited). Default: 3. */
  maxRunsPerTask?: number;
  /** Max halted/failed `dg_edg_run` runs allowed per task before forcing fallback (0 = unlimited). Default: 2. */
  maxHaltsPerTask?: number;
}

export interface EdgTaskBudget {
  readonly maxRunsPerTask: number;
  readonly maxHaltsPerTask: number;
  readonly runs: number;
  readonly halts: number;
  checkBeforeRun(
    graphHash: string,
  ): { allowed: true } | { allowed: false; code: EdgBudgetRejectionCode; reason: string };
  recordOutcome(cert: EdgCertificate): string | undefined;
  reset(): void;
}

export interface EdgExecutionContext {
  cwd?: string;
  signal?: AbortSignal;
  executeTool: (
    name: string,
    args: unknown,
    options?: { signal?: AbortSignal },
  ) => Promise<unknown>;
  appendEntry?: (customType: string, data?: unknown) => void;
  taskBudget?: EdgTaskBudget;
}

export interface EdgToolResult {
  content: Array<{ type: "text"; text: string }>;
  structuredContent: EdgCertificate;
  details: { cert: EdgCertificate };
  isError: boolean;
}

export const EDG_TOOL_PARAMETERS = {
  type: "object",
  additionalProperties: false,
  required: ["nodes"],
  properties: {
    nodes: {
      type: "array",
      minItems: 1,
      maxItems: MAX_EDG_NODES,
      description:
        "Declarative DAG of 1..6 tool calls with literal arguments executed in topological order.",
      items: {
        type: "object",
        additionalProperties: false,
        required: ["id", "tool", "args"],
        properties: {
          id: {
            type: "string",
            pattern: "^[a-zA-Z0-9_-]{1,32}$",
            description: "Unique node identifier within this graph.",
          },
          tool: {
            type: "string",
            enum: [...ALLOWED_EDG_TOOLS],
            description:
              "Allowed underlying tool name (recursive dg_edg_run and codemode are forbidden).",
          },
          args: {
            type: "object",
            description:
              "Literal JSON object of tool arguments (no cross-node output interpolation).",
          },
          after: {
            type: "array",
            items: { type: "string" },
            description:
              "Optional predecessor node IDs that must finish before this node runs.",
          },
          guard: {
            type: "object",
            additionalProperties: false,
            description:
              "Optional precondition checked against predecessor receipts before executing this node.",
            properties: {
              requireOk: { type: "boolean" },
              exitCode: { type: "integer" },
              stdoutContains: { type: "string" },
              stdoutNotContains: { type: "string" },
              fileExists: { type: "string" },
            },
          },
        },
      },
    },
    maxWallMs: {
      type: "number",
      minimum: MIN_WALL_MS,
      maximum: MAX_WALL_MS,
      description:
        "Wall-clock budget in milliseconds (clamped to [1000, 120000], default 60000).",
    },
  },
} as const;

interface PiToolContextLike {
  cwd?: string;
  signal?: AbortSignal;
  executeTool(
    name: string,
    args: unknown,
    options?: { signal?: AbortSignal },
  ): Promise<unknown>;
}

interface PiExtensionApiLike {
  registerTool(tool: {
    name: string;
    label: string;
    description: string;
    promptSnippet?: string;
    promptGuidelines?: string[];
    parameters: Record<string, unknown>;
    defaultActive?: boolean;
    reachesTools?: (input: Record<string, unknown>) => readonly string[];
    execute: (
      toolCallId: string,
      params: Record<string, unknown>,
      signal: AbortSignal | undefined,
      onUpdate: unknown,
      ctx: PiToolContextLike,
    ) => Promise<EdgToolResult>;
  }): void;
  appendEntry?: (customType: string, data?: unknown) => void;
  on?: (event: string, handler: (...args: unknown[]) => void) => void;
}

function parseNonNegIntEnv(raw: string | undefined, fallback: number): number {
  if (raw === undefined || raw.trim().length === 0) return fallback;
  const n = Number(raw.trim());
  if (!Number.isInteger(n) || n < 0) return fallback;
  return n;
}

export function resolveTaskBudgetOptionsFromEnv(
  env: NodeJS.ProcessEnv = process.env,
): EdgTaskBudgetOptions {
  return {
    maxRunsPerTask: parseNonNegIntEnv(
      env.DG_EDG_MAX_RUNS_PER_TASK,
      DEFAULT_MAX_RUNS_PER_TASK,
    ),
    maxHaltsPerTask: parseNonNegIntEnv(
      env.DG_EDG_MAX_HALTS_PER_TASK,
      DEFAULT_MAX_HALTS_PER_TASK,
    ),
  };
}

/**
 * Per-task execution guard that prevents over-batching and DAG retry loops on
 * small or failing tasks. When a cap is reached, further `dg_edg_run` calls fail
 * immediately with guidance to finish remaining steps using standard tools.
 */
export function createEdgTaskBudget(
  opts: EdgTaskBudgetOptions = {},
): EdgTaskBudget {
  const maxRunsPerTask =
    opts.maxRunsPerTask !== undefined &&
    Number.isInteger(opts.maxRunsPerTask) &&
    opts.maxRunsPerTask >= 0
      ? opts.maxRunsPerTask
      : DEFAULT_MAX_RUNS_PER_TASK;
  const maxHaltsPerTask =
    opts.maxHaltsPerTask !== undefined &&
    Number.isInteger(opts.maxHaltsPerTask) &&
    opts.maxHaltsPerTask >= 0
      ? opts.maxHaltsPerTask
      : DEFAULT_MAX_HALTS_PER_TASK;

  let runs = 0;
  let halts = 0;
  const haltedHashes = new Set<string>();

  return {
    get maxRunsPerTask() {
      return maxRunsPerTask;
    },
    get maxHaltsPerTask() {
      return maxHaltsPerTask;
    },
    get runs() {
      return runs;
    },
    get halts() {
      return halts;
    },
    checkBeforeRun(graphHash: string) {
      if (graphHash.length > 0 && haltedHashes.has(graphHash)) {
        return {
          allowed: false,
          code: "duplicate_halted_graph",
          reason:
            "duplicate_halted_graph: identical DAG already halted in this task; finish directly with standard tools (read/edit/bash) instead of retrying.",
        };
      }
      if (maxHaltsPerTask > 0 && halts >= maxHaltsPerTask) {
        return {
          allowed: false,
          code: "task_halt_cap_exceeded",
          reason: `task_halt_cap_exceeded: ${halts}/${maxHaltsPerTask} dg_edg_run halts reached in this task; finish remaining steps directly with standard tools (read/edit/bash).`,
        };
      }
      if (maxRunsPerTask > 0 && runs >= maxRunsPerTask) {
        return {
          allowed: false,
          code: "task_batch_cap_exceeded",
          reason: `task_batch_cap_exceeded: ${runs}/${maxRunsPerTask} dg_edg_run batches used in this task; finish remaining steps directly with standard tools (read/edit/bash).`,
        };
      }
      return { allowed: true };
    },
    recordOutcome(cert: EdgCertificate): string | undefined {
      runs += 1;
      if (!cert.completed) {
        halts += 1;
        if (cert.graphHash) {
          haltedHashes.add(cert.graphHash);
        }
      }
      if (maxHaltsPerTask > 0 && halts >= maxHaltsPerTask) {
        return `dg_edg_run halt cap reached (${halts}/${maxHaltsPerTask}); use standard tools (read/edit/bash) for any remaining steps.`;
      }
      if (maxRunsPerTask > 0 && runs >= maxRunsPerTask) {
        return `dg_edg_run task batch cap reached (${runs}/${maxRunsPerTask}); use standard tools (read/edit/bash) for any remaining steps.`;
      }
      return undefined;
    },
    reset() {
      runs = 0;
      halts = 0;
      haltedHashes.clear();
    },
  };
}

function isPlainObject(value: unknown): value is Record<string, unknown> {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    return false;
  }
  return Object.prototype.toString.call(value) === "[object Object]";
}

function canonicalJson(value: unknown): string {
  if (value === null || typeof value !== "object") {
    return JSON.stringify(value);
  }
  if (Array.isArray(value)) {
    return `[${value.map((item) => (item === undefined ? "null" : canonicalJson(item))).join(",")}]`;
  }
  const obj = value as Record<string, unknown>;
  const keys = Object.keys(obj).sort();
  const pairs: string[] = [];
  for (const key of keys) {
    const entry = obj[key];
    if (entry === undefined) continue;
    pairs.push(`${JSON.stringify(key)}:${canonicalJson(entry)}`);
  }
  return `{${pairs.join(",")}}`;
}

/** Deterministic 16-char SHA-256 hex digest over canonical JSON of `nodes`. */
export function computeGraphHash(nodes: readonly unknown[]): string {
  return createHash("sha256").update(canonicalJson(nodes)).digest("hex").slice(0, 16);
}

/** Returns the unique allowed underlying tool names referenced by `input.nodes`. */
export function reachesTools(input: Record<string, unknown>): string[] {
  if (!input || typeof input !== "object" || !Array.isArray(input.nodes)) {
    return [];
  }
  const seen = new Set<string>();
  for (const rawNode of input.nodes) {
    if (
      rawNode &&
      typeof rawNode === "object" &&
      "tool" in rawNode &&
      typeof (rawNode as { tool: unknown }).tool === "string"
    ) {
      const toolName = (rawNode as { tool: string }).tool;
      if (ALLOWED_EDG_TOOLS_SET.has(toolName)) {
        seen.add(toolName);
      }
    }
  }
  return [...seen];
}

function findClosureViolation(
  value: unknown,
  pathLabel: string,
  depth: number,
  seen: WeakSet<object>,
): string | undefined {
  if (depth > MAX_ARGS_DEPTH) {
    return `${pathLabel}: nesting exceeds maximum depth (${MAX_ARGS_DEPTH})`;
  }
  if (typeof value === "string") {
    for (const pattern of FORBIDDEN_INTERPOLATION_PATTERNS) {
      const match = value.match(pattern);
      if (match) {
        return `${pathLabel}: literal-argument closure violation (${match[0]})`;
      }
    }
    return undefined;
  }
  if (value === null || typeof value !== "object") {
    return undefined;
  }
  if (seen.has(value)) {
    return `${pathLabel}: circular reference in arguments`;
  }
  seen.add(value);

  if (Array.isArray(value)) {
    for (let i = 0; i < value.length; i += 1) {
      const err = findClosureViolation(value[i], `${pathLabel}[${i}]`, depth + 1, seen);
      if (err) return err;
    }
    seen.delete(value);
    return undefined;
  }

  const obj = value as Record<string, unknown>;
  for (const key of Object.keys(obj)) {
    if (FORBIDDEN_REF_KEYS.has(key)) {
      return `${pathLabel}.${key}: literal-argument closure forbids dynamic reference key "${key}"`;
    }
    const err = findClosureViolation(obj[key], `${pathLabel}.${key}`, depth + 1, seen);
    if (err) return err;
  }
  seen.delete(value);
  return undefined;
}

function validateGuardShape(rawGuard: unknown, nodeId: string): string | undefined {
  if (rawGuard === undefined) return undefined;
  if (!isPlainObject(rawGuard)) {
    return `node "${nodeId}": guard must be a plain object`;
  }
  for (const key of Object.keys(rawGuard)) {
    if (!ALLOWED_GUARD_KEYS.has(key)) {
      return `node "${nodeId}": unknown guard field "${key}"`;
    }
  }
  if (rawGuard.requireOk !== undefined && typeof rawGuard.requireOk !== "boolean") {
    return `node "${nodeId}": guard.requireOk must be a boolean`;
  }
  if (
    rawGuard.exitCode !== undefined &&
    (typeof rawGuard.exitCode !== "number" || !Number.isInteger(rawGuard.exitCode))
  ) {
    return `node "${nodeId}": guard.exitCode must be an integer`;
  }
  if (rawGuard.stdoutContains !== undefined && typeof rawGuard.stdoutContains !== "string") {
    return `node "${nodeId}": guard.stdoutContains must be a string`;
  }
  if (
    rawGuard.stdoutNotContains !== undefined &&
    typeof rawGuard.stdoutNotContains !== "string"
  ) {
    return `node "${nodeId}": guard.stdoutNotContains must be a string`;
  }
  if (
    rawGuard.fileExists !== undefined &&
    (typeof rawGuard.fileExists !== "string" || rawGuard.fileExists.length === 0)
  ) {
    return `node "${nodeId}": guard.fileExists must be a non-empty string`;
  }
  return undefined;
}

/** Fail-closed structural, security, closure, and acyclic topological validator. */
export function validateEdgGraph(input: unknown): EdgValidationResult {
  if (!isPlainObject(input)) {
    return { ok: false, error: "input must be a plain JSON object" };
  }

  let maxWallMs = DEFAULT_WALL_MS;
  if (input.maxWallMs !== undefined) {
    if (typeof input.maxWallMs !== "number" || !Number.isFinite(input.maxWallMs)) {
      return { ok: false, error: "maxWallMs must be a finite number" };
    }
    maxWallMs = Math.min(MAX_WALL_MS, Math.max(MIN_WALL_MS, Math.floor(input.maxWallMs)));
  }

  if (!Array.isArray(input.nodes)) {
    return { ok: false, error: "nodes must be an array" };
  }
  if (input.nodes.length === 0) {
    return { ok: false, error: "nodes must contain at least 1 node" };
  }
  if (input.nodes.length > MAX_EDG_NODES) {
    return {
      ok: false,
      error: `nodes length ${input.nodes.length} exceeds maximum (${MAX_EDG_NODES})`,
    };
  }

  const normalizedNodes: EdgNode[] = [];
  const nodeById = new Map<string, EdgNode>();
  const indexById = new Map<string, number>();

  for (let i = 0; i < input.nodes.length; i += 1) {
    const raw = input.nodes[i];
    if (!isPlainObject(raw)) {
      return { ok: false, error: `nodes[${i}] must be a plain object` };
    }

    if (typeof raw.id !== "string" || !NODE_ID_RE.test(raw.id)) {
      return {
        ok: false,
        error: `nodes[${i}].id must match ${NODE_ID_RE.source}`,
      };
    }
    if (nodeById.has(raw.id)) {
      return { ok: false, error: `duplicate node id "${raw.id}"` };
    }

    if (typeof raw.tool !== "string" || !ALLOWED_EDG_TOOLS_SET.has(raw.tool)) {
      return {
        ok: false,
        error: `node "${raw.id}": disallowed tool "${String(raw.tool)}"`,
      };
    }

    if (!isPlainObject(raw.args)) {
      return { ok: false, error: `node "${raw.id}": args must be a plain JSON object` };
    }
    const closureErr = findClosureViolation(raw.args, `node("${raw.id}").args`, 0, new WeakSet());
    if (closureErr) {
      return { ok: false, error: closureErr };
    }

    let after: string[] | undefined;
    if (raw.after !== undefined) {
      if (!Array.isArray(raw.after)) {
        return { ok: false, error: `node "${raw.id}": after must be an array of node IDs` };
      }
      const uniqueDeps: string[] = [];
      const depSeen = new Set<string>();
      for (const dep of raw.after) {
        if (typeof dep !== "string" || dep.length === 0) {
          return { ok: false, error: `node "${raw.id}": after entries must be non-empty strings` };
        }
        if (dep === raw.id) {
          return { ok: false, error: `cycle detected: node "${raw.id}" depends on itself` };
        }
        if (!depSeen.has(dep)) {
          depSeen.add(dep);
          uniqueDeps.push(dep);
        }
      }
      after = uniqueDeps;
    }

    const guardErr = validateGuardShape(raw.guard, raw.id);
    if (guardErr) {
      return { ok: false, error: guardErr };
    }

    const node: EdgNode = {
      id: raw.id,
      tool: raw.tool as EdgToolName,
      args: raw.args,
      ...(after !== undefined ? { after } : {}),
      ...(raw.guard !== undefined ? { guard: raw.guard as EdgGuard } : {}),
    };
    normalizedNodes.push(node);
    nodeById.set(node.id, node);
    indexById.set(node.id, i);
  }

  // Validate all predecessor references and build adjacency lists for Kahn's algorithm.
  const inDegree = new Map<string, number>();
  const dependents = new Map<string, string[]>();
  for (const node of normalizedNodes) {
    inDegree.set(node.id, 0);
    dependents.set(node.id, []);
  }

  for (const node of normalizedNodes) {
    for (const depId of node.after ?? []) {
      if (!nodeById.has(depId)) {
        return {
          ok: false,
          error: `node "${node.id}": unknown predecessor "${depId}"`,
        };
      }
      dependents.get(depId)!.push(node.id);
      inDegree.set(node.id, (inDegree.get(node.id) ?? 0) + 1);
    }
  }

  // Deterministic Kahn topological sort: always pop ready node with lowest declaration index.
  const ready: string[] = [];
  for (const node of normalizedNodes) {
    if ((inDegree.get(node.id) ?? 0) === 0) {
      ready.push(node.id);
    }
  }
  const sortByIndex = (a: string, b: string) =>
    (indexById.get(a) ?? 0) - (indexById.get(b) ?? 0);
  ready.sort(sortByIndex);

  const order: EdgNode[] = [];
  while (ready.length > 0) {
    const id = ready.shift()!;
    order.push(nodeById.get(id)!);
    for (const nextId of dependents.get(id) ?? []) {
      const remaining = (inDegree.get(nextId) ?? 1) - 1;
      inDegree.set(nextId, remaining);
      if (remaining === 0) {
        ready.push(nextId);
        ready.sort(sortByIndex);
      }
    }
  }

  if (order.length !== normalizedNodes.length) {
    return { ok: false, error: "cycle detected in EDG graph" };
  }

  return { ok: true, order, maxWallMs };
}

function textFromContent(content: unknown): string {
  if (typeof content === "string") return content;
  if (!Array.isArray(content)) return "";
  const parts: string[] = [];
  for (const block of content) {
    if (
      block &&
      typeof block === "object" &&
      "text" in block &&
      typeof (block as { text: unknown }).text === "string"
    ) {
      parts.push((block as { text: string }).text);
    }
  }
  return parts.join("\n");
}

function readFiniteNumber(obj: Record<string, unknown> | undefined, key: string): number | undefined {
  if (!obj) return undefined;
  const val = obj[key];
  return typeof val === "number" && Number.isFinite(val) ? val : undefined;
}

/**
 * Extracts a normalized receipt from pi's `AgentToolCallOutcome` (wrapped `{ result, isError }`)
 * or a direct `AgentToolResult`-like object.
 */
export function extractReceipt(outcome: unknown): ExtractedReceipt {
  const top = outcome && typeof outcome === "object" ? (outcome as Record<string, unknown>) : {};
  const inner =
    top.result && typeof top.result === "object"
      ? (top.result as Record<string, unknown>)
      : top;

  const isError = Boolean(top.isError === true || inner.isError === true);

  const structured =
    inner.structuredContent && typeof inner.structuredContent === "object"
      ? (inner.structuredContent as Record<string, unknown>)
      : top.structuredContent && typeof top.structuredContent === "object"
        ? (top.structuredContent as Record<string, unknown>)
        : undefined;

  const details =
    inner.details && typeof inner.details === "object"
      ? (inner.details as Record<string, unknown>)
      : top.details && typeof top.details === "object"
        ? (top.details as Record<string, unknown>)
        : undefined;

  const exitCode =
    readFiniteNumber(structured, "exit_code") ??
    readFiniteNumber(structured, "exitCode") ??
    readFiniteNumber(details, "exit_code") ??
    readFiniteNumber(details, "exitCode");

  let stdout: string;
  if (typeof structured?.output === "string") {
    stdout = structured.output;
  } else if (typeof structured?.stdout === "string") {
    stdout = structured.stdout;
  } else {
    stdout = textFromContent(inner.content ?? top.content);
  }

  return {
    isError,
    ...(exitCode !== undefined ? { exitCode } : {}),
    stdout,
  };
}

function isPathInsideCwd(cwd: string, candidate: string): { safe: boolean; resolved: string } {
  if (candidate.length === 0 || candidate.includes("\0")) {
    return { safe: false, resolved: "" };
  }
  const base = path.resolve(cwd);
  const resolved = path.resolve(base, candidate);
  const rel = path.relative(base, resolved);
  if (rel.startsWith("..") || path.isAbsolute(rel)) {
    return { safe: false, resolved };
  }
  return { safe: true, resolved };
}

/** Evaluates a node's guard against its predecessor receipts and working directory. */
export function evaluateGuard(
  guard: EdgGuard | undefined,
  predReceipts: readonly GuardReceiptInput[],
  cwd: string,
): GuardEvaluationResult {
  const requireOk = guard?.requireOk ?? true;
  if (requireOk) {
    for (const pred of predReceipts) {
      if (pred.isError) {
        return {
          passed: false,
          reason: `guard_require_ok: predecessor "${pred.id ?? "unknown"}" returned error`,
        };
      }
    }
  }

  if (!guard) {
    return { passed: true };
  }

  if (guard.exitCode !== undefined) {
    let target: GuardReceiptInput | undefined;
    for (let i = predReceipts.length - 1; i >= 0; i -= 1) {
      if (predReceipts[i].tool === "bash") {
        target = predReceipts[i];
        break;
      }
    }
    if (!target) {
      for (let i = predReceipts.length - 1; i >= 0; i -= 1) {
        if (predReceipts[i].exitCode !== undefined) {
          target = predReceipts[i];
          break;
        }
      }
    }
    if (!target || target.exitCode === undefined) {
      return {
        passed: false,
        reason: `guard_exit_code: no bash predecessor exit code (expected ${guard.exitCode})`,
      };
    }
    if (target.exitCode !== guard.exitCode) {
      return {
        passed: false,
        reason: `guard_exit_code: expected ${guard.exitCode}, got ${target.exitCode}`,
      };
    }
  }

  const combinedStdout = predReceipts
    .map((pred) => pred.stdout ?? pred.snippet ?? "")
    .join("\n");

  if (guard.stdoutContains !== undefined && !combinedStdout.includes(guard.stdoutContains)) {
    return {
      passed: false,
      reason: `guard_stdout_contains: missing "${guard.stdoutContains}"`,
    };
  }

  if (
    guard.stdoutNotContains !== undefined &&
    guard.stdoutNotContains.length > 0 &&
    combinedStdout.includes(guard.stdoutNotContains)
  ) {
    return {
      passed: false,
      reason: `guard_stdout_not_contains: matched forbidden "${guard.stdoutNotContains}"`,
    };
  }

  if (guard.fileExists !== undefined) {
    const check = isPathInsideCwd(cwd, guard.fileExists);
    if (!check.safe) {
      return {
        passed: false,
        reason: `guard_file_exists: path escapes cwd ("${guard.fileExists}")`,
      };
    }
    if (!fs.existsSync(check.resolved)) {
      return {
        passed: false,
        reason: `guard_file_exists: missing "${guard.fileExists}"`,
      };
    }
    try {
      const realBase = fs.realpathSync(path.resolve(cwd));
      const realTarget = fs.realpathSync(check.resolved);
      const realRel = path.relative(realBase, realTarget);
      if (realRel.startsWith("..") || path.isAbsolute(realRel)) {
        return {
          passed: false,
          reason: `guard_file_exists: symlink escapes cwd ("${guard.fileExists}")`,
        };
      }
    } catch {
      return {
        passed: false,
        reason: `guard_file_exists: unreadable "${guard.fileExists}"`,
      };
    }
  }

  return { passed: true };
}

function boundSnippet(text: string, maxChars = MAX_SNIPPET_CHARS): string {
  if (text.length <= maxChars) return text;
  const suffix = "\n...[truncated]";
  return `${text.slice(0, Math.max(0, maxChars - suffix.length))}${suffix}`;
}

function safeAppendCert(
  appendEntry: EdgExecutionContext["appendEntry"],
  cert: EdgCertificate,
): void {
  try {
    appendEntry?.("dgate_edg_cert", cert);
  } catch {
    // fail-open: telemetry persistence must never break tool execution
  }
}

function formatCertSummary(cert: EdgCertificate, budgetNotice?: string): string {
  const status = cert.completed ? "COMPLETED" : `HALTED at ${cert.haltedAt ?? "unknown"}`;
  const lines: string[] = [
    `EDG ${status} (${cert.executedNodes}/${cert.totalNodes} nodes, omittedTurns=${cert.omittedTurns}, hash=${cert.graphHash}, ${cert.durationMs}ms)`,
  ];
  if (cert.haltReason) {
    lines.push(`haltReason: ${cert.haltReason}`);
  }
  if (budgetNotice) {
    lines.push(`budgetNotice: ${budgetNotice}`);
  }
  for (const r of cert.receipts) {
    const exitPart = r.exitCode !== undefined ? ` exit=${r.exitCode}` : "";
    const state = r.isError ? "ERROR" : "OK";
    lines.push(`- [${r.id}] ${r.tool} ${state}${exitPart} (${r.durationMs}ms)`);
    if (r.snippet.length > 0) {
      lines.push(r.snippet);
    }
  }
  return lines.join("\n");
}

/** Validates and executes an EDG graph fail-closed, returning compact receipts + CCS cert. */
export async function executeEdgGraph(
  input: unknown,
  ctx: EdgExecutionContext,
): Promise<EdgToolResult> {
  const startedAt = Date.now();
  const rawNodes =
    isPlainObject(input) && Array.isArray(input.nodes) ? input.nodes : [];
  const graphHash = computeGraphHash(rawNodes);

  if (ctx.taskBudget) {
    const budgetCheck = ctx.taskBudget.checkBeforeRun(graphHash);
    if (!budgetCheck.allowed) {
      const cert: EdgCertificate = {
        schemaVersion: 1,
        graphHash,
        totalNodes: rawNodes.length,
        executedNodes: 0,
        omittedTurns: 0,
        completed: false,
        haltedAt: "__budget__",
        haltReason: budgetCheck.reason,
        durationMs: Date.now() - startedAt,
        receipts: [],
      };
      safeAppendCert(ctx.appendEntry, cert);
      return {
        content: [{ type: "text", text: formatCertSummary(cert) }],
        structuredContent: cert,
        details: { cert },
        isError: true,
      };
    }
  }

  const validation = validateEdgGraph(input);
  if (!validation.ok) {
    const cert: EdgCertificate = {
      schemaVersion: 1,
      graphHash,
      totalNodes: rawNodes.length,
      executedNodes: 0,
      omittedTurns: 0,
      completed: false,
      haltedAt: "__validation__",
      haltReason: `validation_error: ${validation.error}`,
      durationMs: Date.now() - startedAt,
      receipts: [],
    };
    const budgetNotice = ctx.taskBudget?.recordOutcome(cert);
    safeAppendCert(ctx.appendEntry, cert);
    return {
      content: [{ type: "text", text: formatCertSummary(cert, budgetNotice) }],
      structuredContent: cert,
      details: { cert },
      isError: true,
    };
  }

  const { order, maxWallMs } = validation;
  const cwd = ctx.cwd ?? process.cwd();
  const receipts: EdgNodeReceipt[] = [];
  const fullReceiptsById = new Map<string, GuardReceiptInput>();

  let haltedAt: string | undefined;
  let haltReason: string | undefined;

  for (const node of order) {
    if (ctx.signal?.aborted) {
      haltedAt = node.id;
      haltReason = "aborted";
      break;
    }

    const elapsed = Date.now() - startedAt;
    if (elapsed >= maxWallMs) {
      haltedAt = node.id;
      haltReason = `wall_budget_exceeded: ${elapsed}ms >= ${maxWallMs}ms`;
      break;
    }

    const predReceipts: GuardReceiptInput[] = [];
    for (const predId of node.after ?? []) {
      const rec = fullReceiptsById.get(predId);
      if (rec) predReceipts.push(rec);
    }

    const guardResult = evaluateGuard(node.guard, predReceipts, cwd);
    if (!guardResult.passed) {
      haltedAt = node.id;
      haltReason = guardResult.reason ?? "guard_failed";
      break;
    }

    const nodeStart = Date.now();
    const remainingMs = Math.max(1, maxWallMs - (nodeStart - startedAt));
    const nodeController = new AbortController();
    let timedOut = false;

    const onParentAbort = () => {
      nodeController.abort(ctx.signal?.reason ?? new Error("aborted"));
    };
    if (ctx.signal) {
      if (ctx.signal.aborted) {
        onParentAbort();
      } else {
        ctx.signal.addEventListener("abort", onParentAbort, { once: true });
      }
    }
    const timeoutId = setTimeout(() => {
      timedOut = true;
      nodeController.abort(new Error("wall_budget_exceeded"));
    }, remainingMs);

    let extracted: ExtractedReceipt;
    try {
      const outcome = await ctx.executeTool(node.tool, node.args, {
        signal: nodeController.signal,
      });
      extracted = extractReceipt(outcome);
    } catch (err) {
      const msg = err instanceof Error ? err.message : String(err);
      extracted = { isError: true, stdout: msg };
    } finally {
      clearTimeout(timeoutId);
      ctx.signal?.removeEventListener("abort", onParentAbort);
    }

    const nodeDurationMs = Date.now() - nodeStart;
    const receipt: EdgNodeReceipt = {
      id: node.id,
      tool: node.tool,
      isError: extracted.isError,
      ...(extracted.exitCode !== undefined ? { exitCode: extracted.exitCode } : {}),
      durationMs: nodeDurationMs,
      snippet: boundSnippet(extracted.stdout),
    };
    receipts.push(receipt);
    fullReceiptsById.set(node.id, {
      id: node.id,
      tool: node.tool,
      isError: extracted.isError,
      ...(extracted.exitCode !== undefined ? { exitCode: extracted.exitCode } : {}),
      stdout: extracted.stdout,
    });

    if (timedOut) {
      haltedAt = node.id;
      haltReason = `wall_budget_exceeded: node "${node.id}" exceeded remaining budget`;
      break;
    }

    if (extracted.isError) {
      haltedAt = node.id;
      haltReason = "tool_error";
      break;
    }
  }

  const executedNodes = receipts.length;
  const completed = haltedAt === undefined && executedNodes === order.length;
  const cert: EdgCertificate = {
    schemaVersion: 1,
    graphHash,
    totalNodes: order.length,
    executedNodes,
    omittedTurns: Math.max(0, executedNodes - 1),
    completed,
    ...(haltedAt !== undefined ? { haltedAt } : {}),
    ...(haltReason !== undefined ? { haltReason } : {}),
    durationMs: Date.now() - startedAt,
    receipts,
  };

  const budgetNotice = ctx.taskBudget?.recordOutcome(cert);
  safeAppendCert(ctx.appendEntry, cert);

  return {
    content: [{ type: "text", text: formatCertSummary(cert, budgetNotice) }],
    structuredContent: cert,
    details: { cert },
    isError: Boolean(cert.haltedAt),
  };
}

export default function (pi: PiExtensionApiLike): void {
  const taskBudget = createEdgTaskBudget(resolveTaskBudgetOptionsFromEnv());
  pi.on?.("before_agent_start", () => {
    taskBudget.reset();
  });
  pi.on?.("session_start", () => {
    taskBudget.reset();
  });

  pi.registerTool({
    name: "dg_edg_run",
    label: "dgate EDG",
    description:
      "Execute a declarative 1..6 node DAG of literal-argument tool calls (read/edit/write/bash/grep/find/ls) with optional predecessor guards in a single turn, halting fail-closed on any guard miss or tool error and returning a compact CCS omission certificate.",
    promptSnippet:
      "Batch 2-6 known-argument tool calls into ONE turn (multi-file reads + test, or edit -> test -> verify). Skip on tiny single-file fixes; max 3 batches/task.",
    promptGuidelines: [
      "Use dg_edg_run when batching 2-6 literal-argument calls eliminates real turns (e.g. reading 2+ source/test files + running the initial failing test in one batch, or chaining edit -> test -> smoke-check with `after` and `guard: { requireOk: true, exitCode: 0 }`).",
      "Skip dg_edg_run on small single-file 1-2 edit tasks or single-tool calls — direct read/edit/bash avoids DAG construction overhead and reasoning-token bloat.",
      "Limit dg_edg_run to at most 2-3 batches per task (intake batch, then fix+verify batch); if a batch halts on an edit or test error, finish directly with standard tools instead of retrying DAGs, and return a brief final summary as soon as tests pass.",
      "Do not use cross-node output placeholders in `args`; fall back to a normal turn whenever a later argument depends on unseen output.",
    ],
    parameters: EDG_TOOL_PARAMETERS,
    defaultActive: false,
    reachesTools,
    execute: async (_toolCallId, params, signal, _onUpdate, ctx) =>
      executeEdgGraph(params, {
        cwd: ctx.cwd,
        signal: signal ?? ctx.signal,
        executeTool: (name, args, opts) => ctx.executeTool(name, args, opts),
        appendEntry: (customType, data) => pi.appendEntry?.(customType, data),
        taskBudget,
      }),
  });
}
