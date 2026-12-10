import test from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(here, "..");

function readText(relPath) {
  return fs.readFileSync(path.join(root, relPath), "utf8");
}

function exists(relPath) {
  return fs.existsSync(path.join(root, relPath));
}

function countLines(text) {
  if (text.length === 0) return 0;
  return text.split(/\r?\n/).length - (text.endsWith("\n") ? 1 : 0);
}

function listFiles(dirRel, extensions) {
  const start = path.join(root, dirRel);
  if (!fs.existsSync(start)) return [];
  const files = [];

  function walk(dir) {
    for (const entry of fs.readdirSync(dir, { withFileTypes: true })) {
      const absPath = path.join(dir, entry.name);
      if (entry.isDirectory()) {
        walk(absPath);
      } else if (entry.isFile() && extensions.includes(path.extname(entry.name))) {
        files.push(path.relative(root, absPath).split(path.sep).join("/"));
      }
    }
  }

  walk(start);
  return files.sort();
}

function unique(values) {
  return [...new Set(values)];
}

function stripFencedCode(markdown) {
  const kept = [];
  let inFence = false;
  for (const line of markdown.split(/\r?\n/)) {
    if (/^\s*```/.test(line)) {
      inFence = !inFence;
      continue;
    }
    if (!inFence) kept.push(line);
  }
  return kept.join("\n");
}

function stripInlineCode(markdown) {
  return markdown.replace(/`[^`\n]*`/g, "");
}

function markdownLinks(markdown) {
  const clean = stripInlineCode(stripFencedCode(markdown));
  const links = [];
  const pattern = /(?<!!)\[[^\]\n]*\]\(([^)\n]+)\)/g;
  let match;
  while ((match = pattern.exec(clean)) !== null) {
    let raw = match[1].trim();
    if (!raw) continue;
    if (raw.startsWith("<")) {
      const close = raw.indexOf(">");
      if (close === -1) continue;
      raw = raw.slice(1, close);
    } else {
      raw = raw.split(/\s+/)[0];
    }
    if (raw) links.push(raw);
  }
  return links;
}

function isExternalTarget(target) {
  return target.startsWith("//") || /^[a-zA-Z][a-zA-Z0-9+.-]*:/.test(target);
}

function decodeTarget(target) {
  try {
    return decodeURIComponent(target);
  } catch {
    return target;
  }
}

function resolveMarkdownTarget(sourceRel, target) {
  const withoutAnchor = decodeTarget(target.split("#", 1)[0]);
  if (!withoutAnchor) return null;
  return path.normalize(path.join(path.dirname(sourceRel), withoutAnchor)).split(path.sep).join("/");
}

function markdownFilesForLinkAudit() {
  return unique([
    "README.md",
    "README.ko.md",
    ...listFiles("docs", [".md"]),
    ...listFiles("skills/dgate", [".md"]),
    ...listFiles(".herdr/roles", [".md"]),
  ]).filter(exists);
}

function parseCommandsArray(rustSource) {
  const commandsIndex = rustSource.indexOf("COMMANDS");
  assert.notEqual(commandsIndex, -1, "crates/dgate-cli/src/lib.rs must define COMMANDS");
  const assignment = rustSource.indexOf("=", commandsIndex);
  assert.notEqual(assignment, -1, "COMMANDS must be assigned");
  const open = rustSource.indexOf("[", assignment);
  assert.notEqual(open, -1, "COMMANDS must be an array");

  let depth = 0;
  let end = -1;
  let inString = false;
  let escaped = false;
  for (let index = open; index < rustSource.length; index += 1) {
    const char = rustSource[index];
    if (inString) {
      if (escaped) {
        escaped = false;
      } else if (char === "\\") {
        escaped = true;
      } else if (char === '"') {
        inString = false;
      }
      continue;
    }
    if (char === '"') {
      inString = true;
    } else if (char === "[") {
      depth += 1;
    } else if (char === "]") {
      depth -= 1;
      if (depth === 0) {
        end = index;
        break;
      }
    }
  }

  assert.notEqual(end, -1, "COMMANDS array must close");
  const body = rustSource.slice(open + 1, end);
  return [...body.matchAll(/"([^"]+)"/g)].map((match) => match[1]);
}

function escapeRegExp(value) {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

function hasStructuredCommandDocumentation(markdown, command) {
  const escaped = escapeRegExp(command);
  const patterns = [
    new RegExp("^\\s*\\|\\s*`(?:dg\\s+)?" + escaped + "`\\s*\\|", "m"),
    new RegExp("^\\s{0,3}#{2,6}\\s+(?:\\d+(?:\\.\\d+)*\\s+)?`(?:dg\\s+)?" + escaped + "`(?:\\s|$)", "m"),
    new RegExp("^\\s*dg\\s+" + escaped + "(?:\\s|$)", "m"),
  ];
  return patterns.some((pattern) => pattern.test(markdown));
}

function hasTableKeyRow(markdown, key) {
  return markdown.split(/\r?\n/).some((line) => {
    if (!line.trim().startsWith("|")) return false;
    const cells = line.split("|").map((cell) => cell.trim().replace(/`/g, ""));
    return cells[1] === key;
  });
}

test("R10-01/R10-07: Diátaxis hub, llms.txt, tutorials, how-to, reference, and explanation manuals exist and are indexed", () => {
  const requiredStaticFiles = [
    "docs/README.md",
    "llms.txt",
    "llms-full.txt",
    "docs/tutorials/first-parallel-run.md",
    "docs/how-to/pipeline-and-merge-train.md",
    "docs/reference/cli-reference.md",
    "docs/reference/troubleshooting.md",
    "docs/reference/exit-codes.md",
    "docs/reference/environment-variables.md",
    "docs/explanation/architecture-and-mental-model.md",
  ];
  for (const relPath of requiredStaticFiles) {
    assert.ok(exists(relPath), `${relPath} must exist`);
  }

  const tutorials = listFiles("docs/tutorials", [".md"]);
  const howTos = listFiles("docs/how-to", [".md"]);
  const references = listFiles("docs/reference", [".md"]);
  assert.equal(tutorials.length, 3, "docs/tutorials must contain exactly 3 markdown guides");
  assert.equal(howTos.length, 6, "docs/how-to must contain exactly 6 markdown guides");
  assert.equal(references.length, 5, "docs/reference must contain exactly 5 markdown guides");

  const llms = readText("llms.txt");
  assert.ok(countLines(llms) <= 120, "llms.txt must stay at or below 120 lines");

  const hub = readText("docs/README.md");
  const hubTargets = new Set(
    markdownLinks(hub)
      .filter((target) => !isExternalTarget(target))
      .map((target) => resolveMarkdownTarget("docs/README.md", target))
      .filter(Boolean),
  );
  const expectedLinks = unique([
    "llms.txt",
    "llms-full.txt",
    ...tutorials,
    ...howTos,
    ...references,
    "docs/explanation/architecture-and-mental-model.md",
  ]);
  const missingLinks = expectedLinks.filter((relPath) => !hubTargets.has(relPath));
  assert.deepEqual(missingLinks, [], "docs/README.md must link every onboarding manual");
});

test("R10-02: all 30 Rust CLI subcommands from crates/dgate-cli/src/lib.rs are documented", () => {
  const commands = parseCommandsArray(readText("crates/dgate-cli/src/lib.rs"));
  assert.equal(commands.length, 30, "COMMANDS must contain exactly 30 subcommands");

  const documentation = [
    "README.md",
    "README.ko.md",
    "docs/reference/cli-reference.md",
    "llms-full.txt",
  ].map((relPath) => [relPath, readText(relPath)]);
  for (const command of commands) {
    for (const [relPath, text] of documentation) {
      assert.ok(
        hasStructuredCommandDocumentation(text, command),
        `${relPath} must document CLI subcommand ${command} in a command table row, command heading, or dg usage line`,
      );
    }
  }
});

test("R10-03: zero broken relative markdown links across README, docs, skills, and roles", () => {
  const broken = [];
  for (const relPath of markdownFilesForLinkAudit()) {
    for (const target of markdownLinks(readText(relPath))) {
      if (target.startsWith("#") || isExternalTarget(target)) continue;
      const withoutAnchor = decodeTarget(target.split("#", 1)[0]);
      if (!withoutAnchor) continue;
      const normalizedTarget = withoutAnchor.replace(/\\/g, "/");
      if (/(^|\/)\.verify(\/|$)/.test(normalizedTarget)) {
        broken.push(`${relPath} -> ${target} (.verify links are forbidden)`);
        continue;
      }
      const resolved = resolveMarkdownTarget(relPath, target);
      if (resolved && !exists(resolved)) {
        broken.push(`${relPath} -> ${target} (missing ${resolved})`);
      }
    }
  }
  assert.deepEqual(broken, []);
});

test("R10-04: README.md and README.ko.md maintain H2 structural parity and factual accuracy", () => {
  const english = readText("README.md");
  const korean = readText("README.ko.md");
  const h2Count = (text) => text.split(/\r?\n/).filter((line) => /^##\s/.test(line)).length;
  assert.equal(h2Count(english), h2Count(korean), "README H2 counts must match");

  for (const [name, text] of [["README.md", english], ["README.ko.md", korean]]) {
    assert.match(text, /\b30\b/, `${name} must document the 30-command surface`);
    assert.doesNotMatch(text, /29\s+commands/i, `${name} must not claim 29 commands`);
    assert.ok(!text.includes("29개 명령"), `${name} must not claim 29개 명령`);
    assert.ok(text.includes("556"), `${name} must keep the 556 Rust test count`);
    assert.ok(text.includes("576"), `${name} must keep the 576 total test count`);
    assert.equal(hasTableKeyRow(text, "Enter"), false, `${name} must not contain phantom TUI Enter rows`);
    assert.equal(hasTableKeyRow(text, "?"), false, `${name} must not contain phantom TUI ? rows`);
  }
});

test("R10-05: skills/dgate/AGENTS-BLOCK.md keeps all content inside dgate:begin..dgate:end markers", () => {
  const text = readText("skills/dgate/AGENTS-BLOCK.md");
  const begin = text.indexOf("<!-- dgate:begin");
  const endMarker = "<!-- dgate:end -->";
  const end = text.indexOf(endMarker);
  assert.ok(begin >= 0, "dgate:begin marker must exist");
  assert.ok(end > begin, "dgate:end marker must follow dgate:begin");

  const managed = text.slice(begin, end);
  assert.ok(managed.includes("TODO 위치 등록"), "TODO location rule must stay inside the managed block");
  const trailing = text.slice(end + endMarker.length);
  assert.equal(trailing.trim(), "", "no non-empty content may follow dgate:end");
});

test("R10-06: JSON config samples and roster example parse cleanly with zero angle-bracket placeholders", () => {
  const jsonFiles = [
    ".herdr/roster.example.json",
    "docs/limits.sample.json",
    "docs/pricing.sample.json",
  ];
  for (const relPath of jsonFiles) {
    assert.doesNotThrow(() => JSON.parse(readText(relPath)), `${relPath} must parse as JSON`);
  }
  const combined = jsonFiles.map(readText).join("\n");
  assert.doesNotMatch(combined, /<[a-z-]+-model>/, "JSON examples must not contain angle-bracket model placeholders");

  const onboardingDocs = unique([
    "README.md",
    "README.ko.md",
    "docs/README.md",
    "llms.txt",
    "llms-full.txt",
    "docs/tutorials/getting-started.md",
    "docs/tutorials/zero-hc-solo-onboarding.md",
    "docs/tutorials/first-parallel-run.md",
    "docs/how-to/roster-and-models.md",
    "docs/how-to/pipeline-and-merge-train.md",
    "docs/how-to/web-dashboard-and-remote.md",
    "docs/how-to/security-and-guard-hooks.md",
    "docs/how-to/companion-skills-integration.md",
    "docs/reference/cli-reference.md",
    "docs/reference/configuration-schemas.md",
    "docs/reference/troubleshooting.md",
    "docs/v2-ssot-migration.md",
    ".herdr/roles/lead.md",
    ".herdr/roster.example.json",
    "skills/dgate/AGENTS-BLOCK.md",
    "skills/dgate/SKILL.md",
  ]).filter(exists);
  const forbiddenRegressionPatterns = [
    ["invented enum value solo_edit", /\bsolo_edit\b/],
    ["invented enum value code.write", /\bcode\.write\b/],
    ["invented enum value rt_example", /\brt_example\b/],
    ["invented free cost status", /--cost-status(?:\s+|=)free\b/],
    ["invented roster workers key", /"workers"\s*:/],
    ["broken checkpoint verify --worktree flag", /\bdg checkpoint verify\b[^\n]*--worktree\b/],
    ["broken pre-'--' todo-location positional subcommand", /\bdg todo-location\s+(?:show|clear)\b/],
    ["unsafe trailing bare settle-orphans --no-hc", /\bdg settle-orphans\s+(?:[^\n`]*\s)?--no-hc(?:\s*$|\s*`|\s*\])/m],
    ["optional brackets on required pipeline --fork", /\bdg pipeline (?:step|run|status)\b[^\n]*\[--fork\b/],
    ["nonexistent pipeline phase gate3_pending", /\bgate3_pending\b/],
  ];
  const regressionFindings = [];
  for (const relPath of onboardingDocs) {
    const text = readText(relPath);
    for (const [label, pattern] of forbiddenRegressionPatterns) {
      if (pattern.test(text)) regressionFindings.push(`${relPath}: ${label}`);
    }
    // Check Verdict JSON sections never use invented "head_sha" (PipelineState legitimately has head_sha)
    if (relPath === "docs/tutorials/first-parallel-run.md" || relPath === "docs/reference/troubleshooting.md") {
      if (/"head_sha"\s*:/.test(text)) {
        regressionFindings.push(`${relPath}: invented verdict head_sha key`);
      }
    }
    if (relPath === "docs/reference/configuration-schemas.md") {
      const verdictSection = text.slice(text.indexOf("## 4."), text.indexOf("## 5."));
      if (/"head_sha"\s*:/.test(verdictSection)) {
        regressionFindings.push(`${relPath} §4: invented verdict head_sha key`);
      }
      if (!text.includes("advisor_g3_running")) {
        regressionFindings.push(`${relPath} §7: missing real pipeline phase advisor_g3_running`);
      }
    }
    // Ensure every fenced example of `dg pipeline step|run|status` includes required `--fork`
    const lines = text.split(/\r?\n/);
    for (let i = 0; i < lines.length; i++) {
      const trimmed = lines[i].trim();
      if (/^dg pipeline (?:step|run|status)(?:\s|$)/.test(trimmed)) {
        let block = trimmed;
        let j = i;
        while (block.endsWith("\\") && j + 1 < lines.length) {
          j++;
          block += " " + lines[j].trim();
        }
        if (!block.includes("--fork")) {
          regressionFindings.push(`${relPath}:${i + 1}: dg pipeline step|run|status missing required --fork`);
        }
      }
    }
  }
  assert.deepEqual(regressionFindings, []);
});

test("R10-08: zero PII, personal paths, private Tailscale IPs, or hardcoded secrets in docs/skills/roles", () => {
  const artifacts = unique([
    "README.md",
    "README.ko.md",
    "llms.txt",
    "llms-full.txt",
    ...listFiles("docs", [".md", ".txt", ".json"]),
    ...listFiles("skills/dgate", [".md", ".txt", ".json"]),
    ...listFiles(".herdr/roles", [".md", ".txt", ".json"]),
    ".herdr/roster.example.json",
  ]).filter(exists);
  const forbidden = [
    ["personal macOS path", /\/Users\/kwak/],
    ["personal Linux path", /\/home\/kwak/],
    ["private Tailscale IP", /\b100\.90\.\d{1,3}\.\d{1,3}\b/],
    ["OpenAI-style secret", /\bsk-[A-Za-z0-9_-]{16,}\b/],
    ["Google API key", /AIza[0-9A-Za-z_-]{20,}/],
    ["GitHub personal access token", /ghp_[A-Za-z0-9]{20,}/],
  ];
  const findings = [];
  for (const relPath of artifacts) {
    const text = readText(relPath);
    for (const [label, pattern] of forbidden) {
      if (pattern.test(text)) findings.push(`${relPath}: ${label}`);
    }
  }
  assert.deepEqual(findings, []);
});

test("R10-09a: docs/reference/exit-codes.md documents all critical exit codes 0-4", () => {
  const relPath = "docs/reference/exit-codes.md";
  assert.ok(exists(relPath), `${relPath} must exist`);
  const text = readText(relPath);
  for (const code of ["0", "1", "2", "3", "4"]) {
    assert.match(text, new RegExp(`\\b${code}\\b`), `${relPath} must document exit code ${code}`);
  }
  for (const contract of ["backprop", "worktree remove", "dgate-tui", "non-TTY", "DgError::Fatal"]) {
    assert.ok(text.includes(contract), `${relPath} must document ${contract}`);
  }
});

test("R10-09b: docs/reference/environment-variables.md documents core DGATE_ and HERDR_ variables", () => {
  const relPath = "docs/reference/environment-variables.md";
  assert.ok(exists(relPath), `${relPath} must exist`);
  const text = readText(relPath);
  const variables = [
    "DGATE_DB_PATH",
    "DECISION_ORCHESTRATOR_DB_PATH",
    "GEMINI_TRICK_DB_PATH",
    "DECISION_API",
    "GEMINI_DECISION_API_KEY",
    "HERDR_ROLE",
    "HERDR_READONLY",
    "HERDR_MERGE_GATE",
    "HERDR_DELEGATE_MODE",
    "DGATE_MAX_WORKTREES",
    "PI_CODING_AGENT_DIR",
    "DGATE_CF_ACCESS_TEAM",
    "DGATE_WAKE_STATE_FILE",
  ];
  for (const variable of variables) {
    assert.ok(text.includes(variable), `${relPath} must document ${variable}`);
  }
});

test("R10-10: docs/verifier-brief-template.md contains required strict dispatch sections and Merge Danger keys", () => {
  const text = readText("docs/verifier-brief-template.md");
  for (const required of ["## Standards", "## Spec", "## Merge Danger", "door:", "blast_radius:"]) {
    assert.ok(text.includes(required), `docs/verifier-brief-template.md must contain ${required}`);
  }
});
