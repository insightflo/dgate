# Exit Codes Reference

[← Docs Hub](../README.md) · [CLI Reference](./cli-reference.md) · [Environment Variables](./environment-variables.md) · [Configuration Schemas](./configuration-schemas.md) · [Troubleshooting](./troubleshooting.md)

This page is the master exit-code contract for `dg`, `dgate-tui`, and `dgate-gui`. It distinguishes ordinary success, usage errors, operational failures, fail-closed verification, checkpoint safety, and child-process passthrough.

> **Critical scripting caveat:** for every `dg` command except `dg wrap`, a core `Fatal` error is currently converted into a stderr line beginning `[dg] db fallback:` plus fallback JSON and **process exit 0**. Scripts must therefore inspect both the exit code and, when JSON is emitted, the JSON `ok` or equivalent success field. Do not treat exit 0 alone as proof that a database-backed operation fully succeeded.

## Master table

| Exit | Meaning | Surfaces | Typical causes | Required operator response |
|---:|---|---|---|---|
| `0` | Success, or a documented fail-open/fallback path | `dg`, `dgate-tui`, `dgate-gui` | Normal success; `dg hook` fail-open output; non-`wrap` `Fatal` fallback; `--help` | Inspect output for fallback markers before trusting automation. |
| `1` | Operational or verification execution failure | `dg`, `dgate-tui` | Checkpoint create/verify/restore failure, `send` unconfirmed after retries, fatal `wrap` failure, merge-train failure, terminal initialization/render failure | Treat as a real failure; preserve stderr and state before retrying. |
| `2` | CLI usage error or policy/blocking rejection | `dg`, `dgate-tui`, `dgate-gui` | Unknown command, missing required flag, duplicate/malformed value flag, strict dispatch block, output-path rejection, non-TTY interactive TUI, bad GUI flag | Correct invocation or remove the policy blockage; do not bypass guards. |
| `3` | Fail-closed verification or pipeline escalation | `dg backprop`, `dg pipeline step`, `dg pipeline run` | Rework/fail verdict, HEAD mismatch, same-model-family verifier rejection, pipeline escalation | Stop the affected line of work, reconcile evidence, and rerun with a valid independent verification path. |
| `4` | SHA-256 checkpoint safety gate | `dg worktree remove` | Checkpoint missing, invalid, or unverified before destructive worktree deletion | Create/verify the checkpoint, then retry removal. `--force` does not bypass this gate. |
| child code | Child process exit passthrough | `dg wrap`, `dg explore`, selected worktree operations | The wrapped or spawned process failed or succeeded with its own status | Debug the child using its own logs/output; wrapper metadata is supplementary. |

## `dg` top-level behavior

| Invocation state | Exit | Notes |
|---|---:|---|
| `dg --help` or `dg -h` as the first argument | `0` | Prints top-level help. |
| Empty invocation with no command | `2` | Prints help because no command was selected. |
| Unknown command | `2` | Prints help. |
| Valid command with missing/invalid required arguments | `2` | Usage error. |
| Non-`wrap` `DgError::Fatal` | `0` with fallback output | Known caveat; see the critical scripting note above. |
| `wrap` fatal error before/around child execution | `1` | `wrap` is the exception to the fatal-fallback exit-0 behavior. |

## Per-command matrix

The matrix uses the following shorthand:

- **Usage** means ordinary CLI validation failure such as a missing required value.
- **Fallback** means the non-`wrap` fatal-to-exit-0 caveat may apply.
- **Child** means a child process exit status can propagate.

| Command | 0 | 1 | 2 | 3 | 4 | Child / passthrough | Important contract |
|---|:---:|:---:|:---:|:---:|:---:|:---:|---|
| `route` | success | — | usage | — | — | — | `--task-kind` is required. `--require-worktree` is displayed in help but ignored by `route`; enforcement belongs to `dispatch`. |
| `gate` | success | — | usage | — | — | — | `--route` and `--tool-class` are required. |
| `close` | success | — | usage/fallback | — | — | — | `--fork` is required. |
| `touch` | success | — | usage/fallback | — | — | — | `--fork` is required. |
| `record` | success | — | usage/fallback | — | — | — | `--route`, `--tool-class`, `--tool`, and `--ok` are required. |
| `backprop` | accepted/applied | — | usage or input validation | fail-closed verification rejection | — | — | Exit 3 covers rework/fail verdicts, HEAD mismatch, and same-model-family verifier rejection. |
| `attempt` | success | — | usage/fallback | — | — | — | `--fork` is required. |
| `retro` | success | — | usage/fallback | — | — | — | `--fork` is required. |
| `reconcile` | success | — | usage/fallback | — | — | — | Reconciles persisted state. |
| `settle-orphans` | success | — | usage/fallback | — | — | — | `--no-hc` has the boolean-parser quirk documented in [Troubleshooting](./troubleshooting.md). |
| `wrap` | wrapper-level success when child status permits | fatal wrapper failure | missing command/usage | — | — | yes | Child exit codes propagate. Missing child command is a usage error. |
| `compact` | success | — | usage/fallback | — | — | — | Defaults: `--max-events 50000`, `--days 30`. |
| `stats` | success | — | usage/fallback | — | — | — | Read-only database connection. |
| `checkpoint create` | success | create failure | usage/unknown subcommand | — | — | — | Exit 1 is the operational failure contract. |
| `checkpoint verify` | verified | verification failure | usage/unknown subcommand | — | — | — | A mismatch is not merely a warning. |
| `checkpoint restore` | restored | restore failure | usage/unknown subcommand | — | — | — | Requires explicit target handling. |
| `worktree remove` | removed or clean no-op | backend failure | usage | — | checkpoint gate | backend exit may surface | Exit 4 means deletion was refused because the SHA-256 checkpoint gate did not verify. `--force` only reaches the underlying git removal; it never bypasses the gate. |
| `report` | report written/rendered | — | output allowlist rejection or usage | — | — | — | Exit 2 protects against disallowed output paths. |
| `hook` | always | — | — | — | — | — | Fail-open: emits `{}` or a normal hook response and exits 0 even when collection/guard work cannot complete. |
| `setup` | success/check complete | — | unknown flag or usage | — | — | — | Only `check`, `json`, `yes`, `force`, `repo`, and `help` are accepted. |
| `dispatch` | plan accepted or dry-run valid | — | `!plan.ok`, strict-mode block, worktree cap, missing brief, usage | — | — | — | Strict mode fails closed. `--require-worktree` is enforced here. |
| `dispatch-mode` | mode shown/set | — | usage/fallback | — | — | — | An invalid mode is a fatal path that may currently surface as fallback exit 0; inspect output. |
| `explore` | launched/completed | — | bad `--cli` or usage | — | — | yes | Child worker exit status can propagate. |
| `send` | confirmed delivery | unconfirmed after retries | usage | — | — | hc delivery failure may be wrapped | Default `--attempts` is 3. |
| `reap` | success | — | hc removal failure; sublead without `--owner`; usage/fallback | — | — | hc errors may be mapped | `--minutes` default is 30. |
| `todo-location` | shown/set/cleared | — | invalid spec/usage/fallback | — | — | — | Repository comes from `--repo` or `DG_REPO`. |
| `suggest-sublead` | success | — | usage/fallback | — | — | — | Advisory, not a hard approval. |
| `suggest-session` | success | — | usage/fallback | — | — | — | Advisory session-sizing signal. |
| `pipeline init` | initialized | operation failure | usage/invalid input | escalation contract may surface in pipeline flow | — | — | Requires `--fork`, `--brief`, and `--branch`. |
| `pipeline step` | transition accepted | operational failure | usage/invalid transition | escalation | — | — | Exit 3 means fail-closed pipeline escalation. |
| `pipeline status` | success | operation failure | usage | — | — | — | Read-oriented status surface. |
| `pipeline run` | completed within step budget | operational failure | usage | escalation | — | child worker statuses feed state | `--max-steps` default is 20. |
| `merge-train` | merge train completed or valid dry run | merge failure | sublead block or usage | — | — | — | A sublead role cannot perform the protected merge action. |
| `footprint scan` | success | — | usage/fallback | — | — | — | `--max-new` is supported even though it is absent from top-level help. |
| `footprint show` | success | — | usage/fallback | — | — | — | Default `--since` window is 2h. |
| `serve` | serving loop started/ended normally | — | usage/fallback | — | — | — | Bind failure is a fatal path that may currently report exit 0 with fallback output; verify before assuming the dashboard is live. |

## `dgate-tui` exit codes

| State | Exit | Notes |
|---|---:|---|
| `--help` or `-h` | `0` | Prints help. |
| Successful interactive or snapshot run | `0` | Snapshot/demo modes are appropriate for non-TTY automation. |
| Bad flag or malformed value | `2` | Use `--help` for the accepted surface. |
| Interactive launch on a non-TTY | `2` | Use `--demo --snapshot` for CI or captured output. |
| Terminal initialization or render failure | `1` | Treat as an operational failure. |

The TUI reads the database read-only and does not accept environment-variable overrides of its own.

## `dgate-gui` exit codes

| State | Exit | Notes |
|---|---:|---|
| `--help` or `-h` | `0` | Prints help. |
| Normal application exit | `0` | Window close after successful startup. |
| Bad flag or malformed value | `2` | Help is printed. |

The GUI hardcodes the `hc` executable name for worker interruption. `HC_BIN` is honored by CLI paths but not by the GUI.

## Child passthrough rules

### `dg wrap`

`dg wrap` is a process supervisor. Once a child command is started, the child exit status is the meaningful completion status and can propagate to the caller. Wrapper-level failures are different:

- no child command after `--` → exit 2
- fatal wrapper failure → exit 1
- child failure → child status passthrough

### `dg explore`

`dg explore` can propagate the spawned worker's exit status. A bad worker selection such as an unsupported `--cli` value is a usage error and exits 2 before the child semantics apply.

### Backend command passthrough

Some maintenance operations ultimately invoke another tool. Where passthrough is documented, the child status is part of the contract; where dgate maps the failure itself, the mapped code in the matrix wins.

## Automation checklist

1. Capture stdout, stderr, and exit code separately.
2. Treat stderr containing `[dg] db fallback:` as failure even when the process status is 0.
3. For JSON output, parse the payload and inspect `ok` or the command-specific success field.
4. Never use `--json=true`; use `--json` or `--json=1`. Otherwise JSON may silently be disabled.
5. Treat exit 3 and exit 4 as safety stops, not retryable noise.
