#!/usr/bin/env bash
# Hard Isolation Gate for dgate Onboarding / Guides / Manuals (ten-round-gate ONB-00)
# Exit codes:
#   0  = All stages PASS
#   10 = Scope violation (file outside allowed onboarding/docs domain touched)
#   11 = Frozen API / CLI / contract violation
#   12 = Security / PII / CDN / eval / JS / Shell / JSON / broken markdown link violation
#   13 = Critical onboarding anchors / structural parity regression
#   14 = CLI --dry-run / TUI / test smoke failure (zero side-effects)
#   15 = Isolated SQLite integrity / mutation or Chrome clone leak violation

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

BASELINE_SHA="9df17844ea84cbb7409cdc615ab9e67adae1a4ea"
ALL_DOCS=0
WITH_CHROME=0

while [[ $# -gt 0 ]]; do
  case "$1" in
    --baseline)
      BASELINE_SHA="${2:?missing value for --baseline}"
      shift 2
      ;;
    --all-docs)
      ALL_DOCS=1
      shift
      ;;
    --with-chrome)
      WITH_CHROME=1
      shift
      ;;
    -h|--help)
      cat <<'USAGE'
Usage: scripts/onboarding_gate.sh [--baseline <SHA>] [--all-docs] [--with-chrome]
Exit codes:
  10 = Scope violation (frozen paths touched)
  11 = Frozen API / contract violation
  12 = Security / PII / syntax / JSON / broken markdown link violation
  13 = Critical onboarding anchor / parity regression
  14 = CLI --dry-run / smoke failure
  15 = Isolated SQLite integrity / mutation or Chrome clone leak
USAGE
      exit 0
      ;;
    *)
      echo "[ONB-GATE] Unknown argument: $1" >&2
      exit 2
      ;;
  esac
done

# Auto-enable full-repo doc checks once the Diataxis hub lands
if [[ -f "$REPO_ROOT/docs/README.md" ]]; then
  ALL_DOCS=1
fi

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/dgate-onb-gate.XXXXXX")"
SERVE_PID=""
cleanup() {
  if [[ -n "$SERVE_PID" ]] && kill -0 "$SERVE_PID" 2>/dev/null; then
    kill "$SERVE_PID" 2>/dev/null || true
    wait "$SERVE_PID" 2>/dev/null || true
  fi
  rm -rf "$TMP_DIR"
}
trap cleanup EXIT

fail() {
  local code="$1"
  shift
  echo "[ONB-GATE][FAIL exit=$code] $*" >&2
  exit "$code"
}

pass() {
  echo "[ONB-GATE][PASS] $*"
}

echo "[ONB-GATE] Repo=$REPO_ROOT Baseline=$BASELINE_SHA AllDocs=$ALL_DOCS"

# ---------------------------------------------------------------------------
# Stage 10 — Hard Scope Isolation Check
# ---------------------------------------------------------------------------
is_allowed_path() {
  local p="$1"
  case "$p" in
    README.md|README.ko.md|TODO.md|llms.txt|llms-full.txt) return 0 ;;
    docs/*) return 0 ;;
    skills/dgate/*) return 0 ;;
    .herdr/roles/*|.herdr/roster.example.json) return 0 ;;
    scripts/onboarding_gate.sh) return 0 ;;
    tests/onboarding-docs.test.ts) return 0 ;;
    *) return 1 ;;
  esac
}

CHANGED_FILES=()
while IFS= read -r line; do
  [[ -n "$line" ]] && CHANGED_FILES+=("$line")
done < <(
  {
    git diff --name-only "$BASELINE_SHA" -- 2>/dev/null || true
    git diff --name-only --cached -- 2>/dev/null || true
    git diff --name-only -- 2>/dev/null || true
    git ls-files --others --exclude-standard 2>/dev/null | grep -v '^\.herdr/context/' || true
  } | sort -u
)

SCOPE_VIOLATIONS=()
for f in "${CHANGED_FILES[@]:-}"; do
  [[ -z "$f" ]] && continue
  if ! is_allowed_path "$f"; then
    SCOPE_VIOLATIONS+=("$f")
  fi
done

if [[ ${#SCOPE_VIOLATIONS[@]} -gt 0 ]]; then
  printf '[ONB-GATE] Forbidden path(s) outside onboarding domain:\n' >&2
  printf '  - %s\n' "${SCOPE_VIOLATIONS[@]}" >&2
  fail 10 "Scope violation (${#SCOPE_VIOLATIONS[@]} forbidden file(s) touched)"
fi
pass "Stage 10: Scope isolation clean (${#CHANGED_FILES[@]} allowed changed file(s))"

# ---------------------------------------------------------------------------
# Stage 11 — Frozen API / CLI / Contract Integrity
# ---------------------------------------------------------------------------
FROZEN_DIFF="$(git diff --name-only "$BASELINE_SHA" -- \
  crates/ Cargo.toml Cargo.lock package.json tsconfig.json \
  .github/ .agents/ scripts/install-global.ts scripts/pi-extensions/ tests/install-global.test.ts 2>/dev/null || true)"
if [[ -n "$FROZEN_DIFF" ]]; then
  echo "$FROZEN_DIFF" >&2
  fail 11 "Frozen runtime/API/config file modified"
fi

DG_BIN="$(command -v dg || echo "$REPO_ROOT/target/release/dg")"
if [[ ! -x "$DG_BIN" ]]; then
  fail 11 "dg binary not found or not executable ($DG_BIN)"
fi

HELP_OUT="$("$DG_BIN" --help 2>&1 || true)"
for required_cmd in route gate dispatch wrap setup serve pipeline merge-train explore footprint suggest-sublead suggest-session todo-location worktree checkpoint; do
  if ! grep -q "$required_cmd" <<<"$HELP_OUT"; then
    fail 11 "dg --help missing frozen command: $required_cmd"
  fi
done

SETUP_JSON="$("$DG_BIN" setup --check --json 2>/dev/null || true)"
node -e '
  const raw = process.argv[1];
  let obj;
  try { obj = JSON.parse(raw); } catch (e) { console.error("Invalid JSON:", e.message); process.exit(1); }
  for (const k of ["ok", "clis", "agents", "roster", "recommendation", "companions"]) {
    if (!(k in obj)) { console.error("Missing contract key:", k); process.exit(1); }
  }
' "$SETUP_JSON" || fail 11 "dg setup --check --json contract broken"

if ! grep -q '<!-- dgate:begin' skills/dgate/AGENTS-BLOCK.md || ! grep -q '<!-- dgate:end -->' skills/dgate/AGENTS-BLOCK.md; then
  fail 11 "skills/dgate/AGENTS-BLOCK.md missing dgate:begin/end markers"
fi
pass "Stage 11: Frozen API & CLI contract intact"

# ---------------------------------------------------------------------------
# Stage 12 — Security / PII / Syntax / JSON / Broken Markdown Links
# ---------------------------------------------------------------------------
bash -n "$REPO_ROOT/scripts/onboarding_gate.sh" || fail 12 "bash -n failed on scripts/onboarding_gate.sh"

if [[ -f "$REPO_ROOT/tests/onboarding-docs.test.ts" ]]; then
  node --check "$REPO_ROOT/tests/onboarding-docs.test.ts" || fail 12 "node --check failed on tests/onboarding-docs.test.ts"
fi

for jf in .herdr/roster.example.json docs/limits.sample.json docs/pricing.sample.json; do
  if [[ -f "$REPO_ROOT/$jf" ]]; then
    node -e 'JSON.parse(require("node:fs").readFileSync(process.argv[1], "utf8"));' "$REPO_ROOT/$jf" \
      || fail 12 "Invalid JSON in $jf"
  fi
done

node - "$REPO_ROOT" "$ALL_DOCS" "${CHANGED_FILES[@]:-}" <<'NODE' || fail 12 "Security/PII/Markdown-link violation"
const fs = require("node:fs");
const path = require("node:path");

const repoRoot = process.argv[2];
const allDocs = process.argv[3] === "1";
const changed = process.argv.slice(4).filter(Boolean);

function walk(dir, out = []) {
  if (!fs.existsSync(dir)) return out;
  for (const ent of fs.readdirSync(dir, { withFileTypes: true })) {
    const full = path.join(dir, ent.name);
    if (ent.isDirectory()) walk(full, out);
    else out.push(path.relative(repoRoot, full));
  }
  return out;
}

const allAllowedFiles = new Set([
  "README.md",
  "README.ko.md",
  "TODO.md",
  "llms.txt",
  "llms-full.txt",
  ".herdr/roster.example.json",
  "tests/onboarding-docs.test.ts",
  ...walk(path.join(repoRoot, "docs")),
  ...walk(path.join(repoRoot, "skills/dgate")),
  ...walk(path.join(repoRoot, ".herdr/roles")),
].filter((p) => fs.existsSync(path.join(repoRoot, p))));

const targets = allDocs
  ? [...allAllowedFiles]
  : changed.filter((p) => p !== "scripts/onboarding_gate.sh" && fs.existsSync(path.join(repoRoot, p)));

const piiRules = [
  { name: "personal macOS path", re: /\/Users\/kwak\b/ },
  { name: "personal Linux path", re: /\/home\/kwak\b/ },
  { name: "private Tailscale IP", re: /\b100\.90\.\d{1,3}\.\d{1,3}\b/ },
  { name: "OpenAI-style secret", re: /\bsk-[A-Za-z0-9]{24,}\b/ },
  { name: "Google API key", re: /\bAIza[0-9A-Za-z_-]{35}\b/ },
  { name: "GitHub token", re: /\bgh[pousr]_[A-Za-z0-9]{30,}\b/ },
  { name: "External script CDN tag", re: /<script\b[^>]*\bsrc=["']https?:\/\//i },
];

const errors = [];

for (const rel of targets) {
  const full = path.join(repoRoot, rel);
  const raw = fs.readFileSync(full, "utf8");

  // Skip self-regex checks inside test assertions that explicitly define PII regexes
  if (rel !== "tests/onboarding-docs.test.ts") {
    for (const rule of piiRules) {
      if (rule.re.test(raw)) {
        errors.push(`[PII/SEC] ${rel}: matched ${rule.name}`);
      }
    }
  }

  if (rel.endsWith(".md")) {
    // Strip fenced code blocks before link extraction
    const lines = raw.split(/\r?\n/);
    let inFence = false;
    let fenceChar = "";
    const linkRe = /!?\[[^\]]*\]\(([^)\s]+)(?:\s+"[^"]*")?\)/g;

    for (let i = 0; i < lines.length; i++) {
      const line = lines[i];
      const fenceMatch = line.match(/^\s*(`{3,}|~{3,})/);
      if (fenceMatch) {
        if (!inFence) {
          inFence = true;
          fenceChar = fenceMatch[1][0];
        } else if (line.trim().startsWith(fenceChar.repeat(3))) {
          inFence = false;
          fenceChar = "";
        }
        continue;
      }
      if (inFence) continue;

      // Strip inline code spans so backticked examples don't trigger false positives
      const cleaned = line.replace(/`[^`]*`/g, "");
      let m;
      while ((m = linkRe.exec(cleaned)) !== null) {
        const href = m[1].trim();
        if (
          !href ||
          href.startsWith("http://") ||
          href.startsWith("https://") ||
          href.startsWith("mailto:") ||
          href.startsWith("#")
        ) {
          continue;
        }
        const targetPart = href.split("#")[0].split("?")[0];
        if (!targetPart) continue;
        const resolved = path.resolve(path.dirname(full), targetPart);
        const relTarget = path.relative(repoRoot, resolved);
        if (relTarget.startsWith(".verify/") || relTarget === ".verify") {
          errors.push(`[GITIGNORED LINK] ${rel}:${i + 1} -> ${href}`);
        } else if (!fs.existsSync(resolved)) {
          errors.push(`[BROKEN LINK] ${rel}:${i + 1} -> ${href} (resolved ${relTarget})`);
        }
      }
    }
  }
}

if (errors.length > 0) {
  for (const e of errors) console.error(e);
  process.exit(1);
}
NODE
pass "Stage 12: Security, PII, syntax, JSON & markdown links clean"

# ---------------------------------------------------------------------------
# Stage 13 — Critical Onboarding Anchors & Parity Regression
# ---------------------------------------------------------------------------
for req_file in README.md README.ko.md skills/dgate/SKILL.md skills/dgate/AGENTS-BLOCK.md; do
  [[ -s "$REPO_ROOT/$req_file" ]] || fail 13 "Required onboarding file missing or empty: $req_file"
done

for marker in "dg setup" "dg serve" "dgate-tui" "dgate-gui"; do
  grep -q "$marker" README.md || fail 13 "README.md missing critical anchor: $marker"
  grep -q "$marker" README.ko.md || fail 13 "README.ko.md missing critical anchor: $marker"
done

if [[ "$ALL_DOCS" -eq 1 ]]; then
  for req_doc in \
    docs/README.md \
    llms.txt \
    llms-full.txt \
    docs/tutorials/getting-started.md \
    docs/tutorials/zero-hc-solo-onboarding.md \
    docs/tutorials/first-parallel-run.md \
    docs/how-to/tui-and-gui-monitoring.md \
    docs/how-to/web-dashboard-and-remote.md \
    docs/how-to/roster-and-models.md \
    docs/how-to/pipeline-and-merge-train.md \
    docs/how-to/security-and-guard-hooks.md \
    docs/how-to/companion-skills-integration.md \
    docs/reference/cli-reference.md \
    docs/reference/environment-variables.md \
    docs/reference/exit-codes.md \
    docs/reference/configuration-schemas.md \
    docs/reference/troubleshooting.md \
    docs/explanation/architecture-and-mental-model.md; do
    [[ -s "$REPO_ROOT/$req_doc" ]] || fail 13 "Missing Diataxis onboarding manual: $req_doc"
  done

  if grep -qE "29 commands|29개 명령" README.md README.ko.md; then
    fail 13 "Stale '29 commands' count still present in README*.md"
  fi
  if grep -qE '^\| `Enter` \||^\| `\?` \|' README.md README.ko.md; then
    fail 13 "Phantom TUI keybindings (Enter/?) still present in README*.md"
  fi
  node -e '
    const fs = require("node:fs");
    const txt = fs.readFileSync("skills/dgate/AGENTS-BLOCK.md", "utf8");
    const b = txt.indexOf("<!-- dgate:begin");
    const e = txt.indexOf("<!-- dgate:end -->");
    if (b < 0 || e < 0 || e <= b) process.exit(1);
    const trailing = txt.slice(e + "<!-- dgate:end -->".length).trim();
    if (trailing.length > 0) { console.error("Trailing text outside managed block:", trailing); process.exit(1); }
  ' || fail 13 "skills/dgate/AGENTS-BLOCK.md has content outside dgate:begin/end"
fi
pass "Stage 13: Critical onboarding anchors & parity intact"

# ---------------------------------------------------------------------------
# Stage 14 & 15 — Isolated SQLite Zero-Mutation + CLI Dry-Run Smoke + Chrome Guard
# ---------------------------------------------------------------------------
ISOLATED_DB="$TMP_DIR/isolated-decision.db"
sqlite3 "$ISOLATED_DB" "CREATE TABLE gate_sentinel(id INTEGER PRIMARY KEY, val TEXT); INSERT INTO gate_sentinel VALUES (1, 'immutable');"
sqlite3 "$ISOLATED_DB" "PRAGMA integrity_check;" | grep -qx "ok" || fail 15 "Isolated SQLite init integrity failed"

db_fingerprint() {
  local db="$1"
  local sha
  sha="$(shasum -a 256 "$db" | awk '{print $1}')"
  local rows
  rows="$(sqlite3 "$db" "SELECT count(*) FROM sqlite_master; SELECT count(*) FROM gate_sentinel;" | tr '\n' ':')"
  echo "${sha}|${rows}"
}

FP_BEFORE="$(db_fingerprint "$ISOLATED_DB")"

# Run zero-side-effect CLI smoke checks against isolated DB
SMOKE_BRIEF="$TMP_DIR/smoke-brief.md"
cat >"$SMOKE_BRIEF" <<'BRIEF'
# Smoke Brief
## Standards
Read-only onboarding gate smoke check.
## Spec
Verify dry-run dispatch planning against README.md:1 without mutations.
## Merge Danger
door: two-way
blast_radius: low (dry-run only)
BRIEF

DGATE_DB_PATH="$ISOLATED_DB" "$DG_BIN" --help >/dev/null || fail 14 "dg --help failed"
DGATE_DB_PATH="$ISOLATED_DB" "$DG_BIN" setup --check --json >/dev/null || fail 14 "dg setup --check --json failed"
DGATE_DB_PATH="$ISOLATED_DB" "$DG_BIN" dispatch --task-kind explore_read --repo "$REPO_ROOT" --brief-file "$SMOKE_BRIEF" --dry-run --json | node -e '
  const d = JSON.parse(require("node:fs").readFileSync(0,"utf8"));
  if (!d || d.ok !== true) process.exit(1);
' || fail 14 "dg dispatch --dry-run smoke failed"

DGATE_DB_PATH="$ISOLATED_DB" "$DG_BIN" suggest-sublead --scopes "README.md,docs/tutorials,docs/reference,skills/dgate" --json | node -e '
  const d = JSON.parse(require("node:fs").readFileSync(0,"utf8"));
  if (!d || !Array.isArray(d.disjoint_groups) || d.disjoint_groups.length < 1) process.exit(1);
' || fail 14 "dg suggest-sublead --scopes smoke failed"

DGATE_DB_PATH="$ISOLATED_DB" "$DG_BIN" suggest-session --role coder --door two-way --files 3 --json | node -e '
  const d = JSON.parse(require("node:fs").readFileSync(0,"utf8"));
  if (!d || !d.mode) process.exit(1);
' || fail 14 "dg suggest-session smoke failed"

DGATE_DB_PATH="$ISOLATED_DB" "$DG_BIN" explore "onboarding gate smoke" --repo "$REPO_ROOT" --dry-run --json | node -e '
  const d = JSON.parse(require("node:fs").readFileSync(0,"utf8"));
  if (!d || d.dry_run !== true) process.exit(1);
' || fail 14 "dg explore --dry-run smoke failed"

TUI_BIN="$(command -v dgate-tui || echo "$REPO_ROOT/target/release/dgate-tui")"
if [[ -x "$TUI_BIN" ]]; then
  DGATE_DB_PATH="$ISOLATED_DB" "$TUI_BIN" --demo --snapshot --cols 120 --rows 36 >/dev/null \
    || fail 14 "dgate-tui --demo --snapshot smoke failed"
fi

node --test "$REPO_ROOT/tests/install-global.test.ts" >/dev/null || fail 14 "tests/install-global.test.ts failed"

if [[ "$ALL_DOCS" -eq 1 && -f "$REPO_ROOT/tests/onboarding-docs.test.ts" ]]; then
  node --test "$REPO_ROOT/tests/onboarding-docs.test.ts" || fail 14 "tests/onboarding-docs.test.ts failed"
fi
pass "Stage 14: CLI --dry-run, TUI snapshot, and Node test suites PASS"

# Stage 15: Verify isolated SQLite DB had ZERO mutations + read-only health check on live DB
FP_AFTER="$(db_fingerprint "$ISOLATED_DB")"
if [[ "$FP_BEFORE" != "$FP_AFTER" ]]; then
  fail 15 "Isolated SQLite mutated during smoke (before=$FP_BEFORE after=$FP_AFTER)"
fi
sqlite3 "$ISOLATED_DB" "PRAGMA integrity_check;" | grep -qx "ok" || fail 15 "Isolated SQLite integrity_check failed"

LIVE_DB="${DGATE_DB_PATH:-$HOME/.local/state/dgate/decision.db}"
if [[ -f "$LIVE_DB" ]]; then
  sqlite3 "file:${LIVE_DB}?mode=ro&immutable=1" "PRAGMA quick_check;" >/dev/null 2>&1 \
    || sqlite3 "file:${LIVE_DB}?mode=ro" "PRAGMA quick_check;" >/dev/null 2>&1 \
    || fail 15 "Live SQLite read-only quick_check failed"
fi

# Stage 15b: macOS Chrome code_sign_clone leak guard + isolated dg serve HTTP read-only probe
snapshot_chrome_clones() {
  find "${TMPDIR:-/tmp}" /private/var/folders -maxdepth 4 -name "com.google.Chrome.code_sign_clone*" 2>/dev/null | sort || true
}

CLONES_BEFORE="$TMP_DIR/clones_before.txt"
CLONES_AFTER="$TMP_DIR/clones_after.txt"
snapshot_chrome_clones > "$CLONES_BEFORE"

# Isolated dg serve read-only probe on ephemeral port
PROBE_PORT="$(node -e 'const n=require("node:net"),s=n.createServer();s.listen(0,"127.0.0.1",()=>{console.log(s.address().port);s.close();});')"
"$DG_BIN" serve --port "$PROBE_PORT" --repo "$REPO_ROOT" --db "$ISOLATED_DB" >"$TMP_DIR/serve.log" 2>&1 &
SERVE_PID="$!"

SERVE_OK=0
for _ in $(seq 1 25); do
  if curl -fsS "http://127.0.0.1:${PROBE_PORT}/api/snapshot" >"$TMP_DIR/snapshot.json" 2>/dev/null; then
    SERVE_OK=1
    break
  fi
  sleep 0.2
done

if [[ "$SERVE_OK" -ne 1 ]]; then
  cat "$TMP_DIR/serve.log" >&2 || true
  fail 15 "Isolated dg serve probe did not respond on 127.0.0.1:${PROBE_PORT}"
fi

curl -fsS "http://127.0.0.1:${PROBE_PORT}/" -o "$TMP_DIR/index.html" || fail 15 "Isolated dg serve / request failed"
grep -qi "dgate" "$TMP_DIR/index.html" || fail 15 "Isolated dg serve / did not render dgate UI"

# Optional Headless Chrome CDP probe with strict macOS code_sign_clone cleanup
if [[ "$WITH_CHROME" -eq 1 ]]; then
  CHROME_BIN="/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
  if [[ -x "$CHROME_BIN" ]]; then
    CDP_PORT="$(node -e 'const n=require("node:net"),s=n.createServer();s.listen(0,"127.0.0.1",()=>{console.log(s.address().port);s.close();});')"
    "$CHROME_BIN" --headless=new --disable-gpu --no-first-run --no-default-browser-check \
      --user-data-dir="$TMP_DIR/chrome-profile" --remote-debugging-port="$CDP_PORT" \
      "http://127.0.0.1:${PROBE_PORT}/" >/dev/null 2>&1 &
    CHROME_PID="$!"
    for _ in $(seq 1 25); do
      if curl -fsS "http://127.0.0.1:${CDP_PORT}/json/version" >"$TMP_DIR/cdp.json" 2>/dev/null; then
        break
      fi
      sleep 0.2
    done
    # Close gracefully via CDP Browser.close over WebSocket
    node -e '
      const fs = require("node:fs");
      const info = JSON.parse(fs.readFileSync(process.argv[1], "utf8"));
      if (!info.webSocketDebuggerUrl) process.exit(0);
      const ws = new WebSocket(info.webSocketDebuggerUrl);
      ws.addEventListener("open", () => ws.send(JSON.stringify({ id: 1, method: "Browser.close" })));
      ws.addEventListener("message", () => { ws.close(); process.exit(0); });
      setTimeout(() => process.exit(0), 2000);
    ' "$TMP_DIR/cdp.json" 2>/dev/null || true
    kill "$CHROME_PID" 2>/dev/null || true
    wait "$CHROME_PID" 2>/dev/null || true
  fi
fi

kill "$SERVE_PID" 2>/dev/null || true
wait "$SERVE_PID" 2>/dev/null || true
SERVE_PID=""

# Verify isolated DB still unmutated after dg serve read-only probe
FP_POST_SERVE="$(db_fingerprint "$ISOLATED_DB")"
if [[ "$FP_BEFORE" != "$FP_POST_SERVE" ]]; then
  fail 15 "Isolated SQLite mutated during dg serve probe"
fi

snapshot_chrome_clones > "$CLONES_AFTER"
NEW_CLONES="$(comm -13 "$CLONES_BEFORE" "$CLONES_AFTER" || true)"
if [[ -n "$NEW_CLONES" ]]; then
  while IFS= read -r dir; do
    [[ -n "$dir" ]] && rm -rf "$dir" 2>/dev/null || true
  done <<<"$NEW_CLONES"
fi
snapshot_chrome_clones > "$CLONES_AFTER"
REMAINING_NEW="$(comm -13 "$CLONES_BEFORE" "$CLONES_AFTER" | grep -c . || true)"
if [[ "$REMAINING_NEW" -ne 0 ]]; then
  fail 15 "Chrome code_sign_clone leak detected (CLONE_COUNT=$REMAINING_NEW)"
fi

pass "Stage 15: Isolated SQLite zero-mutation + dg serve probe PASS (CLONE_COUNT=0)"
echo "[ONB-GATE] ALL STAGES PASS"
exit 0
