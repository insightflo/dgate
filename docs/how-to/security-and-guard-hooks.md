[Docs Hub](../README.md) · [Workflow](../WORKFLOW.md) · [First Parallel Run](../tutorials/first-parallel-run.md)

# How to Harden `dgate` with Security and Guard Hooks

`dgate` is useful in two very different trust postures:

1. **Monitor/router mode** — no repository files are modified by setup.
2. **Guarded orchestration mode** — a repository explicitly opts into agent hooks and stricter delegation controls.

This guide explains what is written, what is enforced, and where the fail-open/fail-closed boundaries are.

## 1. Opt-in repository wiring

Repository wiring is explicit:

```bash
dg setup --repo /path/to/repo
```

It modifies exactly two repository files:

| File | Purpose |
|---|---|
| `.agents/hooks.json` | wires supported agent hook events into `dg hook --guard` / `dg hook --collect` |
| `AGENTS.md` | adds the agent-facing contract/instructions block |

Nothing else is written by this repository opt-in path.

Why monitor/router modes touch zero repo files:

- `dg setup --check` is read-only;
- routing, recording, stats, TUI/GUI monitoring, and web serving use local state and configuration;
- hooks are needed only when you want the agent's own tool-use lifecycle to participate in enforcement and collection.

If a repository has not opted in, do not assume guard hooks are active.

## 2. Guard and collect hook lifecycle

The hook command reads a JSON event on stdin:

```bash
dg hook --guard < event.json
dg hook --collect < event.json
```

Both modes always exit `0` and fail open with `{}` when the hook itself cannot produce a stronger answer.

That contract is deliberate: a broken hook should not permanently freeze every agent action. It also means hook exit code is not the enforcement signal. The JSON emitted to the calling agent/hook runner is the signal, and the agent runtime must honor it.

### 2.1 Guard hook

`--guard` is the pre-action decision point. It can incorporate environment posture such as:

- `HERDR_READONLY=1`
- `HERDR_DELEGATE_MODE=hc`
- `HERDR_MERGE_GATE=1`
- `HERDR_ROLE`
- `HERDR_DB_WRITE`
- `DECISION_READONLY`

Use it to answer questions like:

- Is this role allowed to write?
- Is this tool use read-only enough for the current posture?
- Is delegate work being launched outside the controlled `hc` path?
- Is merge/landing being attempted without a fresh advisor pass?

### 2.2 Collect hook

`--collect` is the observation/collection path. It records or propagates evidence after relevant tool events without pretending that collection alone is a hard security boundary.

Collection is still valuable: it improves later stats, footprint analysis, backpropagation, and incident reconstruction.

## 3. Important hook environment variables

| Variable | Effect |
|---|---|
| `HERDR_READONLY=1` | read-only posture; write-capable actions should be denied or heavily scrutinized |
| `HERDR_DELEGATE_MODE=hc` | delegated worker execution must stay on the controlled `hc` path |
| `HERDR_MERGE_GATE=1` | merge/landing actions require a fresh advisor-pass marker |
| `HERDR_DB_WRITE` | controls whether hook logic may write to DB-backed state |
| `DECISION_READONLY` | read-only decision posture for compatible paths |
| `HERDR_ROLE` | distinguishes lead, sublead, coder, verifier, advisor, and related role gates |
| `HERDR_CONVERSATION` / `HERDR_FORK_ID` | scopes ownership and verdict validation to the active conversation/fork |

The merge gate enforces freshness through an `advisor-pass*` marker file with a 30-minute validity window. If the marker is stale or absent, merge/landing is not approved by the guard posture.

## 4. Soft lead-exploration hints

Exploration hints are intentionally softer than hard guards. They nudge leads away from repeated unexplored delegation but do not freeze the runtime.

Related variables:

| Variable | Purpose |
|---|---|
| `DGATE_EXPLORE_WARN` | enable or tune warning behavior |
| `DGATE_EXPLORE_WARN_THRESHOLD` | streak threshold before warning |
| `DGATE_EXPLORE_STREAK_DIR` | directory used to persist the streak state |

A soft hint is not a security boundary. If unexplored delegation is unacceptable for a repo, combine it with strict dispatch mode, brief standards, verification, and human review.

## 5. Physical dispatch enforcement with `dispatch-mode`

Inspect or set the mode:

```bash
dg dispatch-mode --set strict
dg dispatch-mode --set off
```

`strict` mode physically rejects `delegate_swarm` wraps that do not carry a dispatch-issued `--fork`. The rejection path exits `2`.

This is the difference between advice and enforcement:

- documentation can say “always dispatch first”;
- strict mode makes bypassed `delegate_swarm` execution fail before the worker is launched.

Use `off` only when you intentionally need ad hoc wrapping, local experiments, or migration compatibility.

## 6. Runtime hardening with `dg wrap`

`dg wrap` is the child-process watchdog and evidence recorder. It is useful even when the child is not an AI coding CLI.

### 6.1 Core execution flags

| Flag | Meaning |
|---|---|
| `--route <route>` | route being exercised, required |
| `--tool-class <class>` | tool class being exercised, required |
| `--fork <id>` | fork ownership binding, essential in strict mode |
| `--source <source>` | upstream source/conversation metadata |
| `--project <project>` | project bucket for telemetry |
| `--json` | machine-readable wrap result |

### 6.2 Environment hygiene

| Flag | Meaning |
|---|---|
| `--sanitize-env` | start from a reduced environment instead of inheriting everything |
| `--allow-env <list>` | comma-separated allowlist of environment variables to retain |

Example:

```bash
dg wrap \
  --route delegate_swarm \
  --tool-class file_edit \
  --fork fk_replace_me \
  --sanitize-env \
  --allow-env "PATH,HOME,LANG,LC_ALL" \
  -- ./your-worker-command --safe-example
```

Never put secret values in `--allow-env` unless the child truly needs them. Prefer secret files outside the repository with owner-only permissions.

### 6.3 Stall, heartbeat, and timeout controls

| Flag | Meaning |
|---|---|
| `--stall-ms <ms>` | silence/no-progress window before stall handling |
| `--stall-action kill\|warn` | kill the child/process group or only warn |
| `--max-ms <ms>` | total runtime cap |
| `--heartbeat-ms <ms>` | heartbeat cadence used to distinguish alive work from a dead process |
| `--kill-grace-ms <ms>` | grace period after termination signaling |

Example:

```bash
dg wrap \
  --route delegate_swarm \
  --tool-class shell \
  --fork fk_replace_me \
  --stall-ms 180000 \
  --stall-action kill \
  --max-ms 1800000 \
  --heartbeat-ms 30000 \
  -- ./your-long-command
```

`DGATE_STALL_ACTION`, `DGATE_STALL_MS`, `DGATE_WRAP_RETRY`, `DGATE_WRAP_RETRY_CAUSES`, and `DGATE_USAGE_SOURCE` can provide environment-level defaults, but explicit flags are clearer for security-sensitive runs.

### 6.4 Retry and generation/attempt binding

| Flag | Meaning |
|---|---|
| `--retry` | enable retry behavior |
| `--retry-causes <causes>` | restrict which failure causes may retry |
| `--expected-gen <n>` | expected fork generation |
| `--expected-attempt <n>` | expected attempt within generation |

Retry only idempotent work. Retrying a mutation-heavy coding worker can duplicate edits, reorder patches, or destroy the evidence chain unless the brief and verification flow are designed for it.

### 6.5 Output evidence requirements

| Flag | Meaning |
|---|---|
| `--require-artifact <path>` | require a specific artifact to exist after the child exits |
| `--require-nonempty` | require nonempty relevant output/artifact evidence |
| `--require-stdout-nonempty` | require nonempty stdout |

Example:

```bash
dg wrap \
  --route tool_select \
  --tool-class shell \
  --fork fk_replace_me \
  --require-stdout-nonempty \
  -- ./your-validation-command
```

Evidence requirements convert “the process exited” into “the process produced the evidence this workflow expects.”

### 6.6 Role/label caveat

`--role` and `--label` are scanned from process argv for dashboard slotting, but current `dg wrap` does not validate them as first-class wrap inputs. Spell them exactly and do not treat them as authorization. Authorization comes from strict dispatch mode, fork binding, hooks, and explicit environment posture.

## 7. Filesystem audit with `dg footprint`

Footprint scanning answers: “what files appeared or changed while workers were active?”

Scan explicit roots:

```bash
dg footprint scan \
  --roots "/path/to/repo,/tmp/repo-worktree" \
  --since-min 60
```

Useful scan controls:

| Flag | Meaning |
|---|---|
| `--roots <csv>` | roots to scan |
| `--since-min <minutes>` | only include recent filesystem evidence |
| `--max-new <n>` | cap newly observed files |
| `--no-workers` | omit worker-specific scanning behavior |

Show recent results:

```bash
dg footprint show --since 2h
```

By default, noisy library/cache areas may be excluded. Opt into broader library scanning only when needed:

```bash
DGATE_FOOTPRINT_INCLUDE_LIBRARY=1 dg footprint scan --roots "/path/to/repo" --since-min 60
```

Use footprint data as an audit signal, not proof of intent. A file appearing in a worktree is evidence to review, not automatically a violation.

## 8. Decision API security

The optional external Decision API is controlled by:

| Variable | Meaning |
|---|---|
| `DECISION_API` | `off`, `shadow`, or `on` |
| `DECISION_API_BASE_URL` | API endpoint override |
| `DECISION_API_MODEL` | decision model name |
| `DECISION_API_TIMEOUT_MS` | timeout |
| `GEMINI_DECISION_API_KEY` | key for the optional API |

Store the key only in:

```text
~/.config/herdr-quad/secrets.env
```

The file should be owner-only:

```bash
chmod 600 ~/.config/herdr-quad/secrets.env
```

Rules:

- never commit `secrets.env`;
- never paste the key into prompts, briefs, verdicts, logs, issues, or docs;
- setup checks report key presence only, not the secret value;
- if the key is absent, Decision API behavior automatically downgrades to `off`.

### 8.1 Modes

| Mode | Meaning |
|---|---|
| `off` | deterministic local routing only |
| `shadow` | external API can be evaluated as a shadow signal without becoming the sole authority |
| `on` | external API participates in decisions |

`shadow` is useful for evaluation because it lets you compare advice without surrendering control. `off` is the correct default for zero-cost or keyless environments.

### 8.2 Immutable hard guards

Some inputs are hard guards regardless of external API advice:

- `requires_write=true`
- `forced_split=true`
- `--risk medium`
- `--risk high`

These conditions increase the cost of mistakes. They should push routing toward stronger review, split verification, or rejection — not be overridden because an external model sounds confident.

## 9. Security checklist by layer

### Repository opt-in

- [ ] Ran `dg setup --repo /path/to/repo` intentionally.
- [ ] Verified only `.agents/hooks.json` and `AGENTS.md` changed.
- [ ] Reviewed hook JSON before committing it.
- [ ] Did not commit secrets or personal machine paths.

### Hook posture

- [ ] `HERDR_READONLY=1` for read-only agents.
- [ ] `HERDR_DELEGATE_MODE=hc` when delegation must stay controlled.
- [ ] `HERDR_MERGE_GATE=1` before merge/landing automation.
- [ ] Fresh `advisor-pass*` evidence exists within 30 minutes when required.

### Worker wrapping

- [ ] `--sanitize-env` enabled for untrusted or expensive workers.
- [ ] `--allow-env` is minimal.
- [ ] Stall and total time caps are set.
- [ ] Retry causes are narrow or retry is disabled.
- [ ] Output/artifact requirements match the brief.

### Verification

- [ ] Coder and verifier are different model families.
- [ ] Verdict files bind fork ID and reviewed head SHA.
- [ ] `rework` or malformed verdicts fail closed.
- [ ] Merge train is not run by a sublead.

## 10. Troubleshooting

| Symptom | Meaning | Action |
|---|---|---|
| hook exits `0` even on bad input | intentional fail-open contract | inspect emitted JSON and calling-agent behavior |
| strict mode rejects worker with exit `2` | missing/non-dispatch-issued fork for `delegate_swarm` | dispatch first, then pass the issued `--fork` |
| merge gate blocks landing | missing/stale advisor pass | obtain fresh advisor approval within 30 minutes |
| worker starts with too much environment | `--sanitize-env` omitted | sanitize and use a minimal allowlist |
| silent worker killed too early | `--stall-ms` too short for legitimate quiet compute | raise stall window or require heartbeat/output evidence |
| retry duplicates work | non-idempotent child retried | disable retry or narrow `--retry-causes` |
| Decision API unexpectedly off | key absent | expected fail-safe; configure `secrets.env` securely or keep deterministic mode |
| a fatal path prints fallback but exits `0` | current CLI fallback behavior | inspect output text and treat ambiguous automation as failed until proven otherwise |

Related hardening surface: [Web dashboard and remote](./web-dashboard-and-remote.md) for loopback, tunnel, JWT, and remote-write exposure boundaries.
