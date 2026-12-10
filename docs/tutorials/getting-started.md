# Getting Started with dgate in 5 Minutes

[Docs Hub](../README.md) · Tutorials · How-To · Reference · Explanation

This tutorial takes you from a fresh clone to your first probability-gated dispatch plan and your first cost/timing statistics — in about five minutes, without writing to any real project state. Every command is copy-pasteable.

What you will do:

1. Build dgate (two install options, side by side)
2. Verify your environment with `dg setup --check --json`
3. Understand the four `dg setup` modes before you run any of them
4. Rehearse a dispatch with `dg dispatch --task-kind code_search --dry-run --json` (zero side effects)
5. Read your first `dg stats` output

---

## Prerequisites

- **Rust toolchain** (`cargo`) — required in all cases; dgate v2 is 100% native Rust.
- **Node.js >= 22.6** — *optional*, needed only for the global wrapper installer (Option B below). The runtime itself never executes JavaScript.
- **git** — for worktree isolation features.
- No API keys, no `hc`, no external skills are required for this tutorial. dgate runs standalone with `DECISION_API=off` (the default when no key is configured).

---

## Step 1 — Clone and build

```bash
git clone https://github.com/insightflo/dgate.git
cd dgate
```

Choose **one** of the two install options:

### Option A — Pure Rust (zero Node.js)

```bash
cargo build --release --workspace
./target/release/dg --help
```

This produces four native binaries in `./target/release/`: `dg` (and its `dgate` alias — the same CLI), `dgate-tui` (terminal dashboard), and `dgate-gui` (GPUI desktop app). Use `--workspace`: a plain `cargo build --release` compiles only the default members (core + CLI) and silently skips the TUI and GUI crates. The unified platform statement is: `dgate-gui` (GPUI desktop app) is built and tested in CI on macOS (`--workspace`); Linux and Windows CI test `dgate-core`, `dgate-cli`, and `dgate-tui` only (GUI builds on Linux/Windows are platform-dependent / optional).

To use `dg` from anywhere, either add the directory to your `PATH`:

```bash
export PATH="/path/to/repo/target/release:$PATH"
```

or copy/symlink the binaries into a directory already on your `PATH`, e.g. `~/.local/bin`. Every example below assumes `dg` resolves on `PATH` — substitute `./target/release/dg` if you skipped this.

### Option B — Global wrappers (Node.js >= 22.6)

```bash
npm run build && npm run install:global
```

`npm run build` is exactly `cargo build --release --workspace`. `npm run install:global` is a zero-dependency Node script that writes four small wrapper scripts — `dg`, `dgate`, `dgate-tui`, `dgate-gui` — into `$DGATE_BIN_DIR` or, by default, `~/.local/bin`. It prints a hint if that directory is not on your `PATH`:

```bash
export PATH="$HOME/.local/bin:$PATH"   # add to your shell profile to persist
```

Three wrapper behaviors you must know:

- **Path-bound.** Each wrapper is a tiny `sh` (or `.cmd` on Windows) script with the clone's absolute path baked in, executing `<repo>/target/release/<name>` (falling back to `target/debug/<name>`). If you **move or delete the clone**, or run `cargo clean`, every global command fails with `dg: Rust binary not found — build first: cargo build --release --workspace` (exit 1). Rebuild — or reinstall after relocating — to recover.
- **Stale-binary warning.** After a `git pull` that changed Rust sources, the next `dg` invocation prints a one-line stderr warning: ``[dg] 바이너리가 Rust 소스보다 오래됨 — `npm run rust:build` 갱신 권장 (pull 후 미빌드)``. This is a warning, not an error — but treat it as a prompt: run `npm run build` (equivalently `npm run rust:build`) so the binary matches the sources. Docs-only commits never trigger it, because the check only compares Rust source mtimes.
- **Non-destructive.** Wrappers carry a `# dgate-global-wrapper` marker line; the installer refuses to overwrite or remove any file without that marker. Preview with `npm run install:global -- --dry-run`; remove cleanly with `npm run uninstall:global`.

---

## Step 2 — Verify the environment

```bash
dg setup --check --json
```

`--check` is strictly read-only — it writes nothing regardless of other flags. The output is a single camelCase JSON object. Field by field:

| Field | Type | Meaning |
|---|---|---|
| `ok` | boolean | Overall health verdict — the runtime essentials (git, a usable toolchain) are satisfied. |
| `node` | object | `{version, major, minor, ok}` — Node.js detection; `ok` means `>= 22.6` (only the wrapper installer needs it). |
| `nodeSqlite` | object | `{ok}` — whether Node's built-in `DatabaseSync` loads (installer-era compatibility probe). |
| `git` | object | `{installed, path}` — git detection. |
| `clis` | object | Per-CLI detection map keyed by `claude`, `codex`, `devin`, `pi`, `gemini`, `agy`, `hc`, `cargo`, each `{installed, path}`. Worker CLIs are **optional** — dgate runs with zero of them. |
| `agents` | array | One entry per agent skill directory (`~/.claude`, `~/.gemini`, `~/.codex`, `~/.agents`, `~/.pi/agent`, `~/.cursor`): `{id, dir, exists, skillLinked}`. `skillLinked: true` means the `dgate` skill is linked into that agent's `skills/dgate/SKILL.md`. |
| `roster` | object | `{path, exists, validJson}` for `~/.config/herdr-quad/roster.json`. Absent is fine — a built-in `quota-saver` roster applies. |
| `db` | object | `{path, exists, source}` — which decision DB will be used and why (`source` is `DGATE_DB_PATH`, a legacy alias, or `default`). |
| `secrets` | object | `{envSet, secretsFileExists, configured, path}` — **presence only** of `GEMINI_DECISION_API_KEY`. The key value is never read into the report. Absent means the Decision API auto-downgrades to `off`. |
| `companions` | object | Detection map for optional companion tools (`mistology`, `sdd-tool`, `todo-flow`, `effort-router`, `neverstuck`, `hc`, `gemini-decision-api-key`) — each `{id, installed, required: false, role, detail, installHint, guideUrl}`. `required` is always `false`: companions are never mandatory. |
| `recommendation` | object | `{mode, profileName, roles, reason, agy}` — the roster profile dgate would generate for this machine, with per-slot `cli:model` labels. |
| `discoveredModels` | array | Locally discovered models (100% offline detection — no network calls, no token cost), each `{cli, provider, model, source, tier, tierLabel}`. |
| `companionAdvice` | array | Per-companion verdicts: `{id, name, verdict, reason, howToUse, canAutoInstall, installCommand, installGuide, repoSlug, repoUrl}`. `verdict` is `already_installed`, `recommended`, `optional`, or `skip_overlap` — see [Companion Skills Integration](../how-to/companion-skills-integration.md). |
| `repoHooks` | object \| null | When `--repo <dir>` is also passed: `{repoDir, repoDirExists, hooksJson, excluded}` — whether guard hooks are wired in that repo. |

Representative (trimmed) output on a healthy machine:

```json
{
  "ok": true,
  "clis": {
    "pi":     { "installed": true,  "path": "~/.bun/bin/pi" },
    "devin":  { "installed": true,  "path": "~/.local/bin/devin" },
    "agy":    { "installed": false, "path": null },
    "hc":     { "installed": false, "path": null }
  },
  "roster":  { "path": "~/.config/herdr-quad/roster.json", "exists": false, "validJson": false },
  "secrets": { "envSet": false, "secretsFileExists": false, "configured": false, "path": "~/.config/herdr-quad/secrets.env" },
  "recommendation": { "mode": "fresh", "profileName": "quota-saver", "reason": "…" }
}
```

A machine with **zero** coding CLIs still passes — routing telemetry, monitoring, and the pipeline state machine are CLI-independent.

---

## Step 3 — Know the four `dg setup` modes before choosing one

`dg setup` accepts **only** `--check`, `--json`, `--yes`, `--force`, `--repo`, `--help` — any other flag is a usage error (exit 2).

| Invocation | Writes? | Behavior |
|---|---|---|
| `dg setup` (interactive terminal) | Yes, after prompts | Wizard: writes a tailored `~/.config/herdr-quad/roster.json` from detected CLIs → symlinks the `dgate` skill into detected agent directories → optionally wires repo hooks. |
| `dg setup` (non-TTY, e.g. piped) | No | Falls back to the read-only `--check` report — safe in CI. |
| `dg setup --check` | No | Read-only report, human-readable. Add `--json` for the machine-readable form above (`--json` wins over `--check`; both stay write-free). |
| `dg setup --yes` | Yes, non-interactive | Unattended setup that **preserves a valid existing roster**. If `~/.config/herdr-quad/roster.json` exists and parses, it is left untouched. |
| `dg setup --yes --force` | Yes | Same, but **overwrites** the roster even when a valid one exists. Use when you deliberately want a regenerated roster. |
| `dg setup --repo <dir>` | Yes — exactly 2 repo files | Opt-in guard wiring for one repository: writes `.agents/hooks.json` (PreToolUse/PostToolUse guard+collect hooks) and the managed block inside `AGENTS.md`. Monitor-only and router-only adoption touch **zero** repo files. Details: [Security & Guard Hooks](../how-to/security-and-guard-hooks.md). |

For this tutorial you do **not** need to run the wizard at all — the built-in `quota-saver` roster and default DB path are enough.

---

## Step 4 — Rehearse your first dispatch (zero side effects)

```bash
dg dispatch --task-kind code_search --dry-run --repo . --json
```

`--dry-run` rehearses against an in-memory (`:memory:`) database: it issues **no real fork**, writes **nothing** to `~/.local/state/dgate/decision.db`, and spawns **no** worker processes — the printed `hc`/`dg wrap` commands are a plan, not an execution. Representative output (trimmed; ids and roster values will differ on your machine):

```json
{
  "ok": true,
  "decision": "sharp",
  "taskKind": "code_search",
  "route": "tool_select",
  "toolClass": "code_search",
  "requiresWrite": false,
  "riskLevel": "low",
  "p": 0.92,
  "basis": "prior",
  "samples": 0,
  "forkId": "fk_dry_eeb76e",
  "runId": "eeb76e",
  "sessionName": "exp-0-eeb76e",
  "dbPath": ":memory:",
  "rosterSource": "builtin",
  "sharp_threshold": 0.7,
  "hcCommands": [["env", "HERDR_ROLE=explore", "…", "dg", "wrap", "--route", "tool_select", "…"]]
}
```

How to read the key fields:

- **`p` (0.92) vs `sharp_threshold` (0.7)** — the posterior probability that this task succeeds as a focused single-shot run. `p >= θ_sharp` ⇒ `decision: "sharp"` (spawn a lightweight worker directly); below it ⇒ `"split"` (escalate to a lead-orchestrated decomposition). With zero history the probability is a **prior** (`basis: "prior"`, `samples: 0`); it sharpens as `dg record`/`dg wrap` outcomes accumulate in the DB.
- **`forkId` starting `fk_dry_`** — the dry-run pseudonym. A real (non-`--dry-run`) dispatch issues a persistent `fk_<12-hex>` fork row.
- **`hcCommands`** — the exact argv arrays a full orchestration would execute through the optional `hc` terminal multiplexer. Without `hc`, you run the inner `dg wrap … -- <worker>` portion directly, or use `dg pipeline` (see [Pipeline & Merge Train](../how-to/pipeline-and-merge-train.md)).
- **`rosterSource`** — which roster resolved: `flag` → `env` → `project` → `global` → `builtin`. Precedence details: [Roster & Models](../how-to/roster-and-models.md).

Two accuracy notes that save real debugging time:

- `--json` is a boolean flag: write bare `--json` (or `--json=1`). `--json=true` silently renders the human format instead — see the boolean-flag caveat in [Troubleshooting](../reference/troubleshooting.md).
- If `dg dispatch-mode` was set to `strict` on your machine, dispatch **requires** `--brief-file <path>` pointing to a valid verifier brief (fail-closed). Fresh installs default to `off`; check with `dg dispatch-mode`.

The human-readable form of the same plan:

```
[dispatch] code_search → SHARP p=0.920 θ_sharp=0.7000 fork=fk_dry_eeb76e
  target_repo=/path/to/repo
  roster_source=builtin
  roles: advisor="pi:<advisor-model>" coder="devin:-" explore="pi:<fast-readonly-model>" lead="pi:<lead-model>" verifier="pi:<verifier-model>"
  hc run --bg --name exp-0-eeb76e --cwd /path/to/repo --label dg.fork=fk_dry_eeb76e -- dg wrap --route tool_select --tool-class code_search --fork fk_dry_eeb76e …
```

---

## Step 5 — Your first statistics

`dg stats` is read-only against the decision DB. On a fresh machine (no events yet) the counters are zero — the command still works, which is exactly the point of the standalone router module:

```bash
dg stats
```

```
[stats] cost events=0 known_usd=unavailable unknown=0/0 tokens(in/out/cr/cw)=0/0/0/0 · timing exec=0ms wait=0ms wall=0ms coverage=0.000
```

After workers start running through `dg wrap` (or manual `dg record` entries), the same command breaks down token usage and cost per cost-status bucket (`reported` / `estimated` / `unknown`), plus execution-vs-wait timing and parallel gain. `--cost` or `--timing` alone restricts the output to one half; `--days <n>` windows it (default 14); `--json` emits the full structured form. Cost values require a pricing table — copy [pricing.sample.json](../pricing.sample.json) to `~/.config/herdr-quad/pricing.json` and fill in real provider rates (details: [Roster & Models](../how-to/roster-and-models.md#cost--limits-configuration)).

---

## Where to go next

- **No `hc`, no paid APIs?** Continue with the zero-dependency path: [Zero-hc Solo Onboarding](zero-hc-solo-onboarding.md).
- **Ready for real parallel workers?** [Your First Parallel Run](first-parallel-run.md).
- **Watching workers live:** [TUI & GUI Monitoring](../how-to/tui-and-gui-monitoring.md) · [Web Dashboard & Remote Access](../how-to/web-dashboard-and-remote.md).
- **How the pieces fit:** [Workflow playbook](../WORKFLOW.md) and the dgate skill contract at [skills/dgate/SKILL.md](../../skills/dgate/SKILL.md).
