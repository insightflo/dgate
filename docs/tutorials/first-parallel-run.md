[Docs Hub](../README.md) · [Getting Started](./getting-started.md) · [Verifier Brief Template](../verifier-brief-template.md)

# First Parallel Run: Two Worktrees, Two Coders, Independent Verification

This tutorial walks through a complete two-worktree parallel run:

1. partition scopes;
2. run lightweight pre-coder exploration;
3. write strict-mode briefs;
4. create isolated git worktrees;
5. dispatch two forked tasks;
6. wrap coder sessions with watchdogs;
7. verify with a heterogeneous model family;
8. backpropagate `pass` or `rework` verdicts;
9. checkpoint, reconcile, and clean up safely.

The example uses documentation scopes because they are easy to inspect. The same pattern applies to code scopes when the brief is strict and the merge danger is understood.

> **Safety posture**: use a disposable clone or a repository where you are comfortable creating branches/worktrees. Do not paste real secrets, personal paths, private network addresses, or production credentials into prompts, briefs, verdicts, or logs.

## 0. Prerequisites

You need:

- a built `dg` binary;
- `hc` installed and on `PATH`;
- at least one coding CLI and one verifier-capable CLI;
- a git repository with a clean base branch;
- permission to create branches and worktrees in a scratch area.

Set convenient variables:

```bash
REPO=/path/to/repo
BASE_BRANCH=main
RUN_ID="run-$(date +%Y%m%d-%H%M%S)"
export DGATE_DB_PATH=/tmp/dgate-parallel-tutorial.db
```

If `dg` is not on `PATH`, replace `dg` below with `./target/release/dg` from the built `dgate` repository.

Check the environment read-only:

```bash
dg setup --check --json
```

For paid-API-free deterministic behavior:

```bash
export DECISION_API=off
```

## 1. Check whether the scopes can be partitioned

Use the zero-database preflight form of `dg suggest-sublead`:

```bash
dg suggest-sublead \
  --scopes "docs/a,docs/b" \
  --json
```

Interpretation:

- disjoint scopes such as `docs/a` and `docs/b` are good parallel candidates;
- overlapping scopes require tighter coordination or serial execution;
- the suggestion is a hint, not permission to bypass strict briefs or verification.

If the recommendation says a sublead is unnecessary, you can still run this tutorial manually as two independent coder forks. The point of the exercise is the lifecycle, not maximizing parallelism.

## 2. Run lightweight pre-coder exploration

Exploration builds a compact task map before coders start editing. It is cheap insurance against hallucinated file ownership and missing context.

```bash
dg explore \
  "Map the docs/a and docs/b scopes. Identify file owners, exact edit boundaries, likely validation commands, and merge danger. Do not edit files." \
  --repo "$REPO" \
  --bg \
  --out .herdr/context/task-map.md \
  --json
```

Representative output shape:

```json
{
  "addr": "hc:explore-example",
  "bg": true,
  "out": ".herdr/context/task-map.md"
}
```

Wait for the background session and read its output:

```bash
hc wait <explore-addr>
hc read <explore-addr>
```

Use the task map as input to the brief. If exploration fails, stop and fix the prompt, repo path, or worker CLI setup before dispatching coders.

## 3. Write strict-mode briefs

A strict brief has three required sections:

- `## Standards` — file scope, frozen boundaries, verification requirements;
- `## Spec` — concrete work items with `file:line` anchors;
- `## Merge Danger` — plain lines for `door` and `blast_radius`.

Here is a copyable template for `docs/a`:

```markdown
# Brief: Update docs/a safely

## Standards
- STRICT FILE SCOPE: edit only `docs/a.md`.
- Do not modify tests, build files, lockfiles, or unrelated documentation.
- Keep all links relative and verify every changed command.
- Zero secrets and zero personally identifying information.

## Spec
1. `docs/a.md:1-80` — rewrite the introduction so the first-run sequence is linear.
2. `docs/a.md:81-160` — add one copy-pasteable command block and one troubleshooting table.
3. Run the documentation validation command recorded in `.herdr/context/task-map.md` and report exact PASS/FAIL evidence.

## Merge Danger
door: two-way
blast_radius: low (single documentation file)
```

Create a parallel brief for `docs/b` with `docs/b.md` as its only allowed file.

Why `file:line` anchors matter: when a brief lacks anchors and lacks a `## Context Pack`, the pipeline can automatically enter an `ExploreRunning` phase and the dispatch plan can set `suggestExploreFirst: true`. That is useful, but explicit anchors make the coder cheaper and more deterministic.

Save the briefs under `.herdr/briefs/`, for example:

```text
.herdr/briefs/docs-a.md
.herdr/briefs/docs-b.md
```

## 4. Create isolated worktrees

Create one branch/worktree pair per scope:

```bash
git -C "$REPO" worktree add /tmp/repo-docs-a -b feat/docs-a "$BASE_BRANCH"
git -C "$REPO" worktree add /tmp/repo-docs-b -b feat/docs-b "$BASE_BRANCH"
```

Confirm:

```bash
git -C "$REPO" worktree list
```

Create checkpoint baselines before workers touch anything:

```bash
dg checkpoint create \
  --worktree /tmp/repo-docs-a \
  --repo "$REPO" \
  --run-id "$RUN_ID" \
  --name pre-coder-docs-a

dg checkpoint create \
  --worktree /tmp/repo-docs-b \
  --repo "$REPO" \
  --run-id "$RUN_ID" \
  --name pre-coder-docs-b
```

Checkpoints are sha256-verified restore points. They make worktree removal and recovery deterministic rather than a pile of manual `rm` decisions.

## 5. Issue dispatch forks

Dispatch once per brief. `--dry-run` first:

```bash
dg dispatch \
  --task-kind multi_edit \
  --risk medium \
  --repo /tmp/repo-docs-a \
  --brief-file "$REPO/.herdr/briefs/docs-a.md" \
  --run-id "$RUN_ID" \
  --require-worktree \
  --dry-run \
  --json
```

Inspect the plan. Then issue the real fork:

```bash
dg dispatch \
  --task-kind multi_edit \
  --risk medium \
  --repo /tmp/repo-docs-a \
  --brief-file "$REPO/.herdr/briefs/docs-a.md" \
  --run-id "$RUN_ID" \
  --require-worktree \
  --json
```

Repeat for `docs-b`:

```bash
dg dispatch \
  --task-kind multi_edit \
  --risk medium \
  --repo /tmp/repo-docs-b \
  --brief-file "$REPO/.herdr/briefs/docs-b.md" \
  --run-id "$RUN_ID" \
  --require-worktree \
  --json
```

Record the fork IDs from the JSON:

```bash
FORK_A=fk_replace_with_docs_a_fork
FORK_B=fk_replace_with_docs_b_fork
```

Exit-code note: `dg dispatch` exits `2` when the plan is not valid or the worktree requirement blocks execution. Read the JSON/text output rather than retrying blindly.

## 6. Wrap and start coder sessions

`dg wrap` is the runtime watchdog. It can sanitize the environment, enforce heartbeat/stall windows, cap total runtime, require output evidence, and record the child outcome.

The example below uses the Devin non-interactive pattern required for unattended operation:

```text
sh -c 'exec devin --model <coder-model> --permission-mode dangerous --respect-workspace-trust false --process-model in-process -p "<prompt>" </dev/null'
```

Important details:

- `</dev/null` prevents the child from waiting forever on interactive stdin.
- `--respect-workspace-trust false` is part of the non-interactive trust pattern; use it only inside disposable worktrees and strict briefs.
- `--permission-mode dangerous` is powerful. The containment comes from the worktree, scope, checkpoint, watchdog, and verification layers — not from the model.

Start coder A through `hc`:

```bash
hc run --bg --name coder-docs-a -- \
  dg wrap \
    --route delegate_swarm \
    --tool-class file_edit \
    --role coder \
    --label coder-docs-a \
    --fork "$FORK_A" \
    --project docs-a \
    --sanitize-env \
    --allow-env "PATH,HOME,LANG,LC_ALL" \
    --stall-ms 180000 \
    --stall-action kill \
    --max-ms 3600000 \
    --heartbeat-ms 30000 \
    --require-stdout-nonempty \
    -- sh -c 'exec devin --model <coder-model> --permission-mode dangerous --respect-workspace-trust false --process-model in-process -p "Implement only the approved docs-a brief. Stay inside docs/a.md, verify links/commands, and report exact evidence." </dev/null'
```

Start coder B the same way, replacing names, fork, worktree, and prompt:

```bash
hc run --bg --name coder-docs-b -- \
  dg wrap \
    --route delegate_swarm \
    --tool-class file_edit \
    --role coder \
    --label coder-docs-b \
    --fork "$FORK_B" \
    --project docs-b \
    --sanitize-env \
    --allow-env "PATH,HOME,LANG,LC_ALL" \
    --stall-ms 180000 \
    --stall-action kill \
    --max-ms 3600000 \
    --heartbeat-ms 30000 \
    --require-stdout-nonempty \
    -- sh -c 'exec devin --model <coder-model> --permission-mode dangerous --respect-workspace-trust false --process-model in-process -p "Implement only the approved docs-b brief. Stay inside docs/b.md, verify links/commands, and report exact evidence." </dev/null'
```

Operational notes:

- `--role` and `--label` are scanned from process argv for dashboard slotting. Current `dg wrap` does not validate them itself, so spell `--role coder` exactly; a typo can misfile the worker instead of failing fast.
- `--sanitize-env` plus `--allow-env` is the minimum useful environment. Add only variables that are truly needed.
- `--stall-action kill` is appropriate for unattended worktrees. Use `warn` while debugging a new worker pattern.
- If you need retry semantics, add `--retry` and explicit `--retry-causes`; do not retry a mutation-heavy worker unless the brief is idempotent.

Monitor sessions:

```bash
hc list
hc read coder-docs-a
hc read coder-docs-b
```

## 7. Verify with a heterogeneous model family

The coder and verifier should not share the same model family. If the coder is Devin, use a verifier such as `pi`; if the coder is Claude, use Codex or another non-Claude verifier. The point is independent failure modes, not brand diversity for its own sake.

Set the verifier session/usage root explicitly:

```bash
export PI_CODING_AGENT_DIR=~/.pi/agent-verify
```

Run the verifier against each completed worktree. The verifier must write:

```text
.herdr/verify/<fork>-verdict.json
```

Use this exact JSON envelope for the verdict file. Keys are snake_case; do not substitute camelCase or legacy field names:

```json
{
  "schema_version": 1,
  "fork_id": "fk_replace_me",
  "decision": "pass",
  "reason": "Approved scope is implemented and the required verification evidence passes.",
  "findings": [],
  "merge_danger": {
    "door": "two-way",
    "blast_radius": "low — isolated documentation update"
  },
  "producer_model": "producer-model-placeholder",
  "target_head": "0123456789abcdef0123456789abcdef01234567"
}
```

For rework, keep the same envelope but use `decision: "rework"` and populate `findings` with the verified severity/title/evidence triples:

```json
{
  "schema_version": 1,
  "fork_id": "fk_replace_me",
  "decision": "rework",
  "reason": "One verified requirement is not met.",
  "findings": [
    {
      "severity": "P1",
      "title": "Required verification evidence is missing",
      "evidence": "The required documentation gate was not run, so there is no passing output to inspect."
    }
  ],
  "merge_danger": {
    "door": "two-way",
    "blast_radius": "low — isolated documentation update"
  },
  "producer_model": "producer-model-placeholder",
  "target_head": "0123456789abcdef0123456789abcdef01234567"
}
```

Field rules:

- `schema_version` must be the integer `1`;
- `fork_id` must match the dispatched fork being judged;
- `decision` must be one of `pass`, `rework`, `fail`, or `human` — this tutorial normally expects `pass` or `rework`;
- `reason` must be non-empty and summarize the actual verification decision;
- every finding must use `severity` (`P0`, `P1`, `P2`, or `info`), `title`, and `evidence`;
- `merge_danger.door` must be `one-way` or `two-way`, and `merge_danger.blast_radius` must describe the reviewed change;
- `producer_model` identifies the implementation model for cross-model independence checks;
- `target_head` must be the full 40-character commit SHA at the reviewed worktree `HEAD` and must match `--expected-head` during backpropagation.

Get the expected head explicitly:

```bash
EXPECTED_A="$(git -C /tmp/repo-docs-a rev-parse HEAD)"
EXPECTED_B="$(git -C /tmp/repo-docs-b rev-parse HEAD)"
```

## 8. Backpropagate verdicts

Backpropagation closes the learning loop and enforces fail-closed behavior.

For a passing verdict:

```bash
dg backprop \
  --fork "$FORK_A" \
  --verdict-file ".herdr/verify/${FORK_A}-verdict.json" \
  --expected-head "$EXPECTED_A" \
  --caller-model "<lead-model>" \
  --coder-model "<coder-model>" \
  --producer-model "<verifier-model>"
```

For a rework verdict:

```bash
dg backprop \
  --fork "$FORK_B" \
  --verdict-file ".herdr/verify/${FORK_B}-verdict.json" \
  --expected-head "$EXPECTED_B" \
  --caller-model "<lead-model>" \
  --coder-model "<coder-model>" \
  --producer-model "<verifier-model>"
```

Exit behavior:

- `0`: verdict accepted and backpropagated;
- `2`: usage or validation error;
- `3`: fail-closed verdict path, normally meaning the work is not acceptable as-is and needs rework or escalation.

Do not treat exit `3` as a crash. It is an intentional safety boundary. Re-dispatch a narrow rework brief or escalate to the lead instead of weakening the verifier.

## 9. Inspect telemetry

```bash
dg stats --cost --timing --days 1
```

For a wider report:

```bash
dg report \
  --days 1 \
  --out /tmp/dgate-parallel-report.md
```

Look for:

- stall extensions or kills;
- retry causes;
- pass/rework rates by model family;
- token/cache/cost accounting;
- whether one scope generated disproportionate rework.

## 10. Verify checkpoints before cleanup

List or verify the checkpoint directory used for the run. If you used the default checkpoint root, verify the named checkpoint directory reported by `checkpoint create`; otherwise pass `--checkpoint-root` consistently.

Example shape:

```bash
dg checkpoint verify \
  --dir /path/to/checkpoint-dir
```

If you must restore a worktree before removing it:

```bash
dg checkpoint restore \
  --dir /path/to/checkpoint-dir \
  --target /tmp/repo-docs-a
```

Checkpoint command failures use exit `1`; an unknown checkpoint subcommand uses exit `2`.

## 11. Remove worktrees through the checkpoint gate

Do not remove worker worktrees with bare `rm -rf`. Use the gated command:

```bash
dg worktree remove \
  --worktree /tmp/repo-docs-a \
  --repo "$REPO" \
  --run-id "$RUN_ID" \
  --name post-verify-docs-a

dg worktree remove \
  --worktree /tmp/repo-docs-b \
  --repo "$REPO" \
  --run-id "$RUN_ID" \
  --name post-verify-docs-b
```

Exit `4` means the checkpoint gate blocked removal. Create or repair the checkpoint first. `--force` only passes force through to the final `git worktree remove` after the SHA-256 checkpoint gate succeeds; it never bypasses the checkpoint gate or exit `4`.

## 12. Reconcile, settle, and reap

After workers exit, reconcile persisted state with live reality:

```bash
dg reconcile --json
```

Settle orphaned ownership records:

```bash
dg settle-orphans
```

Preview reaping before removing sessions:

```bash
dg reap --dry-run --minutes 30
```

When the dry run is correct, rerun without `--dry-run` if cleanup is still needed.

Finish with:

```bash
dg stats --cost --timing --days 1
```

## 13. Recovery playbook

| Situation | First response |
|---|---|
| coder is silent but CPU is advancing | let the watchdog extend or kill according to `--stall-action`; inspect `hc read <name>` |
| child exits nonzero | `dg wrap` records the child outcome; inspect stderr/stdout and decide whether retry is idempotent |
| verdict file missing | fail closed; rerun verifier; do not hand-write a passing verdict without evidence |
| verdict exit `3` | create a narrow rework brief; do not weaken gates to force acceptance |
| checkpoint gate exit `4` | create/verify checkpoint, then retry worktree removal |
| dispatch exits `2` | plan invalid or worktree requirement blocked; fix inputs rather than retrying blindly |
| `dg` prints fallback text but exits `0` | inspect the message; several fatal paths currently use fallback output with success exit status |

## 14. Variations to try after the first success

1. Run one coder first and one verifier first, then add the second parallel coder.
2. Replace the coder model family while keeping the verifier fixed.
3. Add `--retry` with a narrow retry cause and compare pass rate plus cost in `dg stats`.
4. Convert the manual lifecycle into `dg pipeline` transitions in [Pipeline and merge train](../how-to/pipeline-and-merge-train.md).
5. Add guard hooks from [Security and guard hooks](../how-to/security-and-guard-hooks.md) only after the unhooked lifecycle is understood.
