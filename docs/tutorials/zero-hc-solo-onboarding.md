[Docs Hub](../README.md) · [Getting Started](./getting-started.md) · [Workflow](../WORKFLOW.md)

# Zero-`hc` Solo Onboarding

This tutorial is for a solo developer who wants to use `dgate` **without** `hc`/`herdr` and **without** paid decision APIs. You will use only local binaries, a temporary SQLite database, and loopback-only monitoring.

You will learn two standalone modules:

1. **Monitor-only**: terminal snapshots, the live TUI, and the local web dashboard.
2. **Router-only**: deterministic routing, gates, outcome recording, cost/timing stats, reports, and scaling hints.

Everything here is copy-pasteable. The exercises write to `/tmp/dgate-tutorial.db`, never to your real state database at `~/.local/state/dgate/decision.db`.

> **Zero-dependency boundary**: `dgate` itself does not require `hc`, `herdr`, companion skills, or a Decision API key. Features that inherently control interactive multi-CLI workers — especially `dg dispatch`, `dg explore`, and `hc`-backed long-running worker sessions — are outside this zero-`hc` path.

## 0. Prerequisites

Build the workspace once from the repository root:

```bash
cargo build --release --workspace
```

Use the release binaries directly:

```bash
DG=./target/release/dg
TUI=./target/release/dgate-tui
```

If you installed the global wrappers with `npm run install:global`, plain `dg` and `dgate-tui` also work. This tutorial uses the explicit `./target/release/...` form so it cannot accidentally invoke a stale wrapper.

Confirm the local installation in read-only mode:

```bash
./target/release/dg setup --check --json
```

`--check` is read-only. In a non-TTY environment, `dg setup` also degrades to the same read-only report instead of starting the interactive wizard.

## 1. Create an isolated sandbox database

Set a temporary database path for the duration of the tutorial:

```bash
export DGATE_DB_PATH=/tmp/dgate-tutorial.db
export DECISION_API=off
```

Why both variables matter:

- `DGATE_DB_PATH` redirects all router telemetry away from the default database. The precedence is `--db` first, then `DGATE_DB_PATH`, then legacy aliases, then the default XDG state path.
- `DECISION_API=off` makes routing deterministic and free. If a key is absent, the Decision API automatically fails safe to `off`; setting it explicitly makes the tutorial reproducible.

For one-shot inspection commands that should leave **no file at all**, you can point the process at SQLite's in-memory database:

```bash
DGATE_DB_PATH=:memory: ./target/release/dg route --task-kind solo_edit --risk low --title "inspect route only" --json
```

`:memory:` is scoped to one process. Use it for dry inspection, not for a record-then-stats sequence, because the next process cannot see the previous process's memory database. The environment-variable form is also uniform across commands whose direct `--db` support differs.

## 2. Module 1 — Monitor-only mode

### 2.1 Capture a deterministic demo snapshot

The TUI has a headless snapshot path that works in CI and other non-TTY environments:

```bash
./target/release/dgate-tui --demo --snapshot --cols 140 --rows 40
```

Expected behavior:

- renders one deterministic terminal frame using demo data;
- exits `0` after the snapshot;
- does not require interactive input;
- does not write to the router database.

Use a shorter render time when you only need a smoke test:

```bash
./target/release/dgate-tui --demo --snapshot --cols 100 --rows 30 --time 1.0
```

### 2.2 Run the interactive demo TUI

In a real terminal:

```bash
./target/release/dgate-tui --demo
```

Try these keys:

| Key | Action |
|---|---|
| `q`, `Q`, `ㅂ`, `Ctrl+C` | quit |
| `a` / `A` | toggle or cycle aggregate view |
| `r` / `R` | refresh |
| `←` / `→` | move horizontally across scopes or columns |
| `Tab` / `Shift+Tab` | move focus forward/backward |
| `1`–`4` | jump directly to compact tabs |

The event loop samples input every 100 ms and refreshes data every 2000 ms. The TUI opens SQLite read-only; it is a monitor, not a control plane.

### 2.3 Observe live local telemetry without `hc`

After you record router outcomes in Module 2, launch the TUI against the tutorial database:

```bash
./target/release/dgate-tui --db /tmp/dgate-tutorial.db --repo /path/to/repo
```

Without `hc`, you will not see rich interactive worker sessions. Live mode still combines operating-system process evidence (the same class of information exposed by `ps`) with router telemetry stored read-only in SQLite. This is useful for answering:

- Which routes were selected?
- Which tool classes passed or failed?
- What did retries, tokens, cost, and duration look like?
- Is a solo edit being escalated toward split/delegate recommendations?

### 2.4 Run the loopback web dashboard

Start the server on the default port:

```bash
./target/release/dg serve --port 4747 --repo /path/to/repo --db /tmp/dgate-tutorial.db
```

`dg serve` binds to `127.0.0.1` only by default. It is not exposed to your LAN unless you place a tunnel or reverse proxy in front of it.

Read the current snapshot:

```bash
curl -s http://127.0.0.1:4747/api/snapshot
```

Open the dashboard in a browser:

```text
http://127.0.0.1:4747/
```

For a live Server-Sent Events stream:

```bash
curl -N http://127.0.0.1:4747/api/stream
```

Stop the server with `Ctrl+C`.

## 3. Module 2 — Router-only mode

Router-only mode answers two questions:

1. **Before acting**: which route and tool class should handle this task?
2. **After acting**: what outcome should be recorded so future routing improves?

No worker dispatch is required.

### 3.1 Route a small solo task

```bash
./target/release/dg route \
  --task-kind solo_edit \
  --risk low \
  --title "fix a small docs typo" \
  --project dgate-tutorial \
  --context "single file; no secrets; reversible" \
  --json
```

Representative output shape:

```json
{
  "route": "solo_edit",
  "task_kind": "solo_edit",
  "risk": "low",
  "decision_api": "off",
  "reasons": ["deterministic local routing"]
}
```

Exact fields can evolve, but the important part is that the command succeeds locally and prints a route decision without calling a paid API.

### 3.2 Evaluate a gate before using a tool class

A gate is a second, narrower decision: “is this route allowed to use this class of tool in this context?”

```bash
./target/release/dg gate \
  --route solo_edit \
  --tool-class file_edit \
  --risk low \
  --project dgate-tutorial \
  --context "tutorial sandbox" \
  --json
```

Use a harder case to see how immutable guards behave:

```bash
./target/release/dg gate \
  --route delegate_swarm \
  --tool-class file_edit \
  --risk high \
  --project dgate-tutorial \
  --context "requires_write=true forced_split=true" \
  --json
```

`requires_write=true`, `forced_split=true`, and medium/high risk are hard-guard inputs. They are not overridden just because the external Decision API is off or unavailable.

### 3.3 Record an outcome manually

`dg record` is the write side of the local learning loop. Required fields are `--route`, `--tool-class`, `--tool`, and `--ok`.

```bash
./target/release/dg record \
  --route solo_edit \
  --tool-class file_edit \
  --tool manual-edit \
  --ok 1 \
  --weight 1 \
  --project dgate-tutorial \
  --input-tokens 1200 \
  --output-tokens 300 \
  --cost-usd 0 \
  --cost-status free \
  --step tutorial-record \
  --command "manual sandbox exercise"
```

Record a failed outcome too, so the stats have both sides:

```bash
./target/release/dg record \
  --route solo_edit \
  --tool-class shell \
  --tool local-test \
  --ok 0 \
  --error "intentional tutorial failure" \
  --project dgate-tutorial \
  --step tutorial-record
```

### 3.4 Inspect cost, timing, and route quality

```bash
./target/release/dg stats --cost --timing --project dgate-tutorial --days 1
```

Useful variations:

```bash
# All projects in the tutorial database
./target/release/dg stats --cost --timing --days 1

# Machine-readable route inspection for a follow-up task
./target/release/dg route \
  --task-kind solo_edit \
  --risk low \
  --title "use recorded evidence" \
  --project dgate-tutorial \
  --json
```

Generate a local report:

```bash
./target/release/dg report \
  --days 1 \
  --project dgate-tutorial \
  --out /tmp/dgate-tutorial-report.md
```

Then inspect the generated Markdown with your normal editor or pager.

### 3.5 Preflight scope partitioning without any database history

`dg suggest-sublead` has a zero-database preflight mode through `--scopes`:

```bash
./target/release/dg suggest-sublead \
  --scopes "docs/tutorials,docs/how-to" \
  --json
```

Use this before creating parallel work. Disjoint scopes are easier to review and merge; overlapping scopes increase merge danger and should make you more conservative.

### 3.6 Decide whether a session should be reused or ephemeral

`dg suggest-session` encodes session hygiene as data. Examples:

```bash
# Verifiers and advisors are always ephemeral by role invariant.
./target/release/dg suggest-session --role verifier --json

# A fresh coder with little context may be reusable.
./target/release/dg suggest-session \
  --role coder \
  --door two-way \
  --files "docs/a.md,docs/b.md" \
  --same-domain 1 \
  --session-tasks 1 \
  --session-turns 4 \
  --compacted 0 \
  --consecutive-errors 0 \
  --json

# A session with repeated errors should reset.
./target/release/dg suggest-session \
  --role coder \
  --door two-way \
  --files "docs/a.md" \
  --session-tasks 5 \
  --session-turns 35 \
  --compacted 1 \
  --consecutive-errors 2 \
  --json
```

The implementation applies a three-second freshness filter for warm reuse and recommends reset at any of these boundaries: two or more consecutive errors, one compaction, five tasks or 35 turns, or below a 70% pass rate.

## 4. What intentionally does not work in this mode

These capabilities are not part of the zero-`hc` promise:

| Capability | Why it is excluded here |
|---|---|
| `dg dispatch` full worker orchestration | plans and launches delegated workers; normally expects worker CLIs and often `hc` |
| `dg explore --bg` | background exploration is an `hc` session workflow |
| `hc wait`, `hc read`, `hc attach` | `hc` is not installed in this tutorial path |
| GUI worker control | `dgate-gui` invokes `hc` directly from `PATH` for control operations |
| merge train operations on real PRs | requires a hosting/CI context beyond local routing |

You can still use `dg wrap` around a purely local command if you want watchdog semantics, but that is an advanced local hardening exercise rather than a requirement for solo onboarding. See [Security and guard hooks](../how-to/security-and-guard-hooks.md).

## 5. Clean teardown

When you are done:

```bash
rm -f /tmp/dgate-tutorial.db /tmp/dgate-tutorial-report.md
unset DGATE_DB_PATH
unset DECISION_API
```

Verify that your real state database was not needed:

```bash
./target/release/dg stats --days 1 --db /tmp/dgate-tutorial.db
```

This last command is only a check against the tutorial database path. If you removed the file already, skip it; the teardown is complete.

## 6. Troubleshooting

| Symptom | Meaning | Action |
|---|---|---|
| `dgate-tui` exits `2` in CI | interactive mode requires a TTY | use `dgate-tui --demo --snapshot --cols 140 --rows 40` |
| `dgate-tui` exits `1` | terminal initialization or rendering failed | retry with a simpler terminal or use `--snapshot` |
| route output ignores external API settings | no `GEMINI_DECISION_API_KEY` is available | expected fail-safe behavior; keep `DECISION_API=off` for deterministic local use |
| a command prints a DB fallback warning but exits `0` | current CLI contract maps many fatal errors to fallback output plus exit `0` | inspect stderr/stdout text; do not rely on exit code alone for those paths |
| wrapper invokes an old binary | repository moved or release binary rebuilt without reinstalling wrappers | rerun `npm run build` and, if needed, `npm run install:global` |

Next: [First parallel run](./first-parallel-run.md) when you are ready to add isolated worktrees and heterogeneous verification.
