[Docs Hub](../README.md) · [Workflow](../WORKFLOW.md) · [Verifier Brief Template](../verifier-brief-template.md)

# How to Run the Pipeline and Merge Train

`dg pipeline` is a deterministic local state machine for the coder → verifier → gate lifecycle. It does not need to spend model tokens to decide which transition comes next; tokens are spent only by the workers you choose to launch at each phase.

`dg merge-train` is the serial landing helper for approved pull requests. It is intentionally conservative and blocks sublead-initiated landing.

Use this guide after you understand the manual lifecycle in [First parallel run](../tutorials/first-parallel-run.md).

## 1. Why the pipeline exists

Manual orchestration has repetitive decision points:

1. Did the coder finish successfully?
2. Is there a valid verifier verdict?
3. Does the final gate pass?
4. Should the work be accepted, reworked, escalated, or landed?

The pipeline persists those transitions locally. The benefits are:

- zero-token deterministic transition logic;
- consistent handling of rework limits;
- explicit escalation instead of silent loops;
- a durable record of coder, verifier, exploration, and final-gate outcomes.

## 2. Lifecycle walkthrough

Operator-level lifecycle:

```text
brief + fork
   |
   v
init
   |
   +-- optional ExploreRunning (automatic or explicit)
   |
   v
coder execution outside the state machine
   |
   +-- pipeline step --event coder-ok
   +-- pipeline step --event coder-fail
   |
   v
verifier execution outside the state machine
   |
   +-- pipeline step --event verdict --verdict-file ...
   |
   v
final gate / G3
   |
   +-- pipeline step --event g3-pass
   +-- pipeline step --event g3-fail
   |
   v
accepted, rework, or escalation
```

`ExploreRunning` is a real automatic phase when context is insufficient. The other names above are operator vocabulary for the lifecycle; always treat `dg pipeline status --fork <fork-id>` output as the authoritative persisted state.

Important boundary: the pipeline does **not** replace the coder or verifier. It records and sequences what happened. Workers still run through `hc`, `dg wrap`, or your chosen supervised launcher.

## 3. Initialize a pipeline

Required inputs for `dg pipeline init`:

- `--fork`
- `--brief`
- `--branch`

Typical form:

```bash
dg pipeline init \
  --fork fk_replace_me \
  --brief /path/to/repo/.herdr/briefs/docs-a.md \
  --branch feat/docs-a \
  --worktree /tmp/repo-docs-a \
  --scope "docs/a.md" \
  --max-reworks 2 \
  --coder-model "<coder-model>" \
  --verifier-model "<verifier-model>" \
  --explore-model "<explore-model>"
```

Useful initialization flags:

| Flag | Meaning |
|---|---|
| `--fork <id>` | fork this pipeline controls |
| `--brief <path>` | strict brief file |
| `--branch <name>` | branch expected to contain the work |
| `--worktree <path>` | isolated worktree path |
| `--scope <scope>` | scope hint used for evaluation/reporting |
| `--max-reworks <n>` | maximum accepted rework cycles before escalation |
| `--coder-model <model>` | coder model metadata/default |
| `--verifier-model <model>` | verifier model metadata/default |
| `--explore-model <model>` | explore model metadata/default |
| `--skip-explore` | request no automatic exploration phase |
| `--with-explore` | force exploration phase |
| `--state-dir <path>` | override pipeline state storage |

Model defaults can also come from `HERDR_CODER_MODEL`, `HERDR_VERIFIER_MODEL`, `HERDR_EXPLORE_MODEL`, and `HERDR_MODEL`, but explicit flags are easier to audit.

## 4. Automatic pre-coder exploration

The pipeline can enter `ExploreRunning` automatically when either condition is true:

- the brief lacks `file:line` anchors;
- the brief lacks a `## Context Pack` section.

This is a fail-safe against sending coders into underspecified work. It costs some exploration time but usually saves implementation rework.

You can influence the behavior:

- omit overrides and write explicit anchors plus a context pack when you want deterministic coding;
- use `--with-explore` when the task is ambiguous even if it has anchors;
- use `--skip-explore` only when the brief is already tightly scoped and the exploration cost is not justified.

### Boolean flag ordering caveat

Current argument parsing has a known hazard for `--skip-explore` and `--with-explore`: they are not classified as presence-only booleans in every build. As a result:

- used as the final token, they can produce `missing value ...` and exit `2`;
- followed by a bare word, that word can be consumed as a value and the flag can evaluate false.

Use the explicit-value form when you need the override:

```bash
dg pipeline init \
  --fork fk_replace_me \
  --brief /path/to/repo/.herdr/briefs/docs-a.md \
  --branch feat/docs-a \
  --skip-explore=1
```

or:

```bash
dg pipeline init \
  --fork fk_replace_me \
  --brief /path/to/repo/.herdr/briefs/docs-a.md \
  --branch feat/docs-a \
  --with-explore=1
```

Keep them before the next `--flag`; do not place a bare positional word immediately after them. See [Troubleshooting](../reference/troubleshooting.md) for parser-edge updates.

## 5. Inspect status

Use:

```bash
dg pipeline status --fork <fork-id>
```

If you initialized a custom state location, inspect with the same state location used by the run. Treat status as the control-plane view; do not hand-edit state files unless you are deliberately repairing a corrupted experiment.

## 6. Advance with `pipeline step --event`

### 6.1 `coder-ok`

Use when the coder completed its child process successfully and produced the expected artifacts/evidence.

```bash
dg pipeline step \
  --fork fk_replace_me \
  --event coder-ok \
  --head "$(git -C /tmp/repo-docs-a rev-parse HEAD)" \
  --context-map /path/to/repo/.herdr/context/task-map.md
```

`--fork` and `--event` are required; useful optional flags include `--head`, `--reason`, `--stalled`, and `--context-map` depending on what the coder session observed.

### 6.2 `coder-fail`

Use when the coder child process failed, stalled permanently, or could not produce a reviewable state.

```bash
dg pipeline step \
  --fork fk_replace_me \
  --event coder-fail \
  --reason "coder exited before verification artifacts were produced"
```

A coder failure is input to the deterministic machine. It does not automatically mean the task is impossible; it may mean the prompt, worker, worktree, or brief needs repair.

### 6.3 `verdict`

Use after the verifier writes the verdict JSON.

```bash
dg pipeline step \
  --fork fk_replace_me \
  --event verdict \
  --head "$(git -C /tmp/repo-docs-a rev-parse HEAD)" \
  --verdict-file /path/to/repo/.herdr/verify/fk_replace_me-verdict.json
```

The verdict file binds the judgment to a fork and reviewed head. Missing, malformed, mismatched, or unsupported verdict content should fail closed rather than silently pass.

### 6.4 `g3-pass`

Use when the final gate accepts the verified result.

```bash
dg pipeline step \
  --fork fk_replace_me \
  --event g3-pass \
  --head "$(git -C /tmp/repo-docs-a rev-parse HEAD)" \
  --pr 123
```

`--pr` records the pull request associated with the accepted work when one exists.

### 6.5 `g3-fail`

Use when the final gate rejects the result.

```bash
dg pipeline step \
  --fork fk_replace_me \
  --event g3-fail \
  --reason "post-verification integration gate failed"
```

A G3 failure is more serious than isolated coder friction because the work already consumed implementation and verification effort. Prefer escalation or a tightly scoped rework over repeated full retries.

## 7. Exit codes and escalation

Pipeline commands use `0`, `1`, `2`, and `3` depending on success, validation/runtime failure, usage failure, and escalation states.

Treat exit `3` as a stop line:

1. do not loop the same brief unchanged;
2. inspect the latest status, verdict, and failing evidence;
3. decide whether the correct response is a narrower rework brief, a different model family, human review, or abandonment.

Repeatedly rerunning the same failing transition without new evidence is exactly what the state machine is meant to prevent.

## 8. Run multiple deterministic steps

`dg pipeline run` advances available deterministic transitions without requiring you to invoke every step manually.

```bash
dg pipeline run \
  --fork fk_replace_me \
  --repo /path/to/repo \
  --max-steps 20 \
  --dry-run
```

Flags:

| Flag | Default | Meaning |
|---|---:|---|
| `--fork <fork-id>` | **required** | pipeline fork identifier to advance |
| `--max-steps <n>` | `20` | maximum deterministic transitions to attempt |
| `--repo <dir>` | current repo context | repository scope |
| `--dry-run` | off | preview transitions without mutating state |

Run a real pass only after the dry run matches your mental model:

```bash
dg pipeline run --fork fk_replace_me --repo /path/to/repo --max-steps 20
```

## 9. Serial PR landing with `dg merge-train`

`dg merge-train` serializes landing work through PRs instead of letting multiple agents independently push-merge in whatever order they finish.

Required input:

- `--pr <number-or-id>`

Typical dry run:

```bash
dg merge-train \
  --pr 123 \
  --repo /path/to/repo \
  --worktree /tmp/repo-docs-a \
  --ci-label "<ci-label>" \
  --max-reruns 2 \
  --poll-interval-ms 30000 \
  --timeout-ms 1800000 \
  --dry-run
```

Then real operation:

```bash
dg merge-train \
  --pr 123 \
  --repo /path/to/repo \
  --worktree /tmp/repo-docs-a \
  --ci-label "<ci-label>" \
  --max-reruns 2 \
  --poll-interval-ms 30000 \
  --timeout-ms 1800000
```

Flag meanings:

| Flag | Meaning |
|---|---|
| `--pr <id>` | pull request to land or track |
| `--repo <dir>` | repository context |
| `--ci-label <label>` | CI/rerun label used by the train workflow |
| `--max-reruns <n>` | maximum CI reruns before giving up |
| `--worktree <path>` | worktree associated with the PR |
| `--poll-interval-ms <ms>` | delay between status polls |
| `--timeout-ms <ms>` | overall timeout |
| `--dry-run` | evaluate without executing landing actions |

### Hard sublead block

If `HERDR_ROLE=sublead`, `dg merge-train` exits `2`. This is intentional: subleads may prepare work but must not independently land it. Escalate to the lead or human release owner.

Other outcomes include `0` for success and `1` for operational failure. As with other `dg` commands, inspect output text as well as status because some fatal CLI paths currently use fallback behavior.

## 10. Smart scaling helpers

### 10.1 `dg suggest-sublead`

Use before deciding whether to add a sublead layer.

Zero-database preflight:

```bash
dg suggest-sublead \
  --scopes "docs/a,docs/b" \
  --json
```

Database-aware form:

```bash
dg suggest-sublead \
  --project my-project \
  --active-workers 4 \
  --json
```

The helper combines database-backed signals across active workload, historical outcomes, and scope pressure. `--scopes` is the preflight path when no useful database history exists yet.

Set a hard cap:

```bash
export DGATE_MAX_SUBLEADS=2
```

or pass the relevant cap flag when invoking dispatch/suggestion flows. More subleads are not automatically better; every additional layer adds coordination and verification cost.

### 10.2 `dg suggest-session`

Use before reusing a warm agent session.

```bash
dg suggest-session \
  --role coder \
  --door two-way \
  --files 2 \
  --same-domain \
  --queued 1 \
  --session-tasks 2 \
  --session-turns 12 \
  --consecutive-errors 0 \
  --json
```

Role invariant:

- `verifier` is always ephemeral;
- `advisor` is always ephemeral.

For other roles, the helper distinguishes warm reuse from ephemeral sessions using freshness and quality signals. A three-second filter is applied when deciding whether reuse is meaningfully fresh.

Automatic reset lines:

| Signal | Reset threshold |
|---|---:|
| consecutive errors | `>= 2` |
| compaction | `>= 1` |
| session tasks | `>= 5` |
| session turns | `>= 35` |
| pass rate | `< 70%` |

If any reset line is crossed, start a fresh session. Warm reuse is an optimization, not an entitlement.

## 11. Recommended operating sequence

1. Write the strict brief.
2. Initialize pipeline with explicit fork/branch/worktree.
3. Let exploration run when anchors/context are weak.
4. Launch coder through `dg wrap` or supervised `hc` flow.
5. Record `coder-ok` or `coder-fail`.
6. Run heterogeneous verifier and record `verdict`.
7. Run final gate and record `g3-pass` or `g3-fail`.
8. Use merge train only after acceptance.
9. Use `dg stats --cost --timing` and `dg report` to decide whether the pattern is actually improving outcomes.

## 12. Troubleshooting

| Symptom | Likely cause | Action |
|---|---|---|
| `missing value for --skip-explore` / `--with-explore` | boolean parser edge | use the explicit `--skip-explore=1` or `--with-explore=1` form and keep another `--flag` after it |
| pipeline escalates with exit `3` | rework/failure boundary reached | inspect evidence; do not blindly retry |
| merge train exits `2` immediately | `HERDR_ROLE=sublead` | escalate landing to lead/human owner |
| merge train never finishes | CI polling timeout or unavailable checks | use `--dry-run`, adjust polling/timeout, inspect CI externally |
| status looks stale | wrong repo/state-dir or manually edited state | rerun with the same explicit paths used at init |
| repeated same failure | unchanged prompt/model/context | introduce new evidence or change the repair hypothesis before retrying |
