[Docs Hub](../README.md)

# `dg` CLI Reference

This is the authoritative operator reference for the audited Rust v2 command surface: all 30 `dg` subcommands plus the `dgate-tui` and `dgate-gui` binaries. It is written from the frozen CLI audit for this onboarding round; where the audit did not establish a default, the tables say `none documented` instead of inventing one.

Related references: [exit codes](./exit-codes.md), [environment variables](./environment-variables.md), [configuration schemas](./configuration-schemas.md), [troubleshooting](./troubleshooting.md), and the [architecture and mental model](../explanation/architecture-and-mental-model.md).

## Global command-line contract

### Invocation grammar

```text
dg <command> [flags] [--] [arguments]
dg <checkpoint|worktree|pipeline|footprint> <subcommand> [flags]
```

- Empty argv prints top-level help and exits `2`.
- `dg --help` and `dg -h` print top-level help and exit `0`, but only when used as the first argument.
- An unknown command prints top-level help and exits `2`.
- CLI usage errors exit `2`.
- Most operational commands exit `0` on success. Important exceptions are documented per command and summarized in [exit-codes.md](./exit-codes.md).

### Flag parser rules that apply everywhere

The shared parser accepts these forms:

```text
--flag value
--flag=value
--boolean-flag
--boolean-flag=1
--
```

Rules and verified quirks:

1. Duplicate flags and missing values are usage errors (`exit 2`).
2. `--json` or `--json=1` enables JSON. `--json=true` does **not** enable JSON; it silently falls back to human output because only the literal value `1` is accepted.
3. Unknown flags are silently stored and ignored by most commands. `dg setup` and `dg dispatch` are stricter and reject unsupported flags.
4. `--no-hc`, `--skip-explore`, and `--with-explore` are parsed by their commands but are missing from the shared boolean-flag table. Always pass `=1` (`--no-hc=1`, `--skip-explore=1`, `--with-explore=1`) — leaving them as the final bare token or placing another `--flag` immediately after them triggers a `missing value` usage error (`exit 2`).
5. `--` terminates option parsing. It is required when passing a wrapped command to `dg wrap`.

### The `DgError::Fatal` exit-0 caveat

Outside `dg wrap`, a fatal error can be converted into stderr text beginning with `[dg] db fallback:` plus fallback JSON and **exit 0**. This is intentional compatibility behavior in the current binary, but it means scripts must not rely on exit code alone.

When consuming JSON, check both conditions:

```sh
out="$(dg stats --days 7 --json 2>err.txt)"; rc=$?
printf '%s' "$out" | python3 -c 'import json,sys; data=json.load(sys.stdin); sys.exit(0 if data.get("ok", True) else 1)'
```

Not every command emits the same JSON shape. For automation, treat nonzero exit as failure, but also inspect stderr for `[dg] db fallback:` and inspect any `ok` field present in JSON output.

## 1. Routing and probability gate

### `dg route`

Score a task and choose the sharp or split route.

```text
dg route --task-kind <kind> [--risk <low|medium|high>] [--title <text>] [--project <name>] [--context <text>] [--decision-api <off|shadow|on>] [--api-eval] [--roster <path> | --profile <name>] [--json]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--task-kind` | enum | **required** | Task kind used by the router. Valid values: `explore_read`, `code_search`, `static_check`, `single_edit`, `multi_edit`, `test_or_deploy`, `swarm_fanout`. |
| `--risk` | enum/string | none documented | Risk hint. `medium` or `high` can force stronger isolation. |
| `--title` | string | none documented | Human-readable task title. |
| `--project` | string | none documented | Project scope for statistics and routing context. |
| `--context` | string | none documented | Additional routing context. |
| `--decision-api` | `off\|shadow\|on` | environment/default resolution | Overrides optional Decision API mode for this invocation. |
| `--api-eval` | boolean | off | Request/evaluate the API path where configured. |
| `--roster` | path | none documented | Use a specific roster file. |
| `--profile` | string | none documented | Use a named roster profile. |
| `--json` | boolean | off | Emit machine-readable JSON; use `--json` or `--json=1`, not `--json=true`. |
| `--require-worktree` | boolean | help-only/ignored here | Shown in help, but **ignored by `route`**; enforced by `dispatch`. |

Exit codes: `0` success; `2` usage error. Fatal database errors may use the exit-0 fallback described above.

Example:

```sh
dg route \
  --task-kind single_edit \
  --risk medium \
  --title "Implement isolated documentation update" \
  --project dgate \
  --json
```

### `dg gate`

Evaluate whether a concrete tool/action may proceed for a route.

```text
dg gate --route <route-id> --tool-class <class> [--fork <fork-id>] [--risk <low|medium|high>] [--conversation <id>] [--project <name>] [--context <text>] [--decision-api <off|shadow|on>] [--api-eval]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--route` | enum | **required** | Route decision point being exercised. Valid values: `file_select`, `tool_select`, `retry_or_abort`, `delegate_swarm`. |
| `--tool-class` | string | **required** | Tool/action class to gate. |
| `--fork` | string | none documented | Fork identity used for scoped state. |
| `--risk` | string | none documented | Risk override or hint. |
| `--conversation` | string | none documented | Conversation ownership scope. |
| `--project` | string | none documented | Project scope. |
| `--context` | string | none documented | Additional gate context. |
| `--decision-api` | `off\|shadow\|on` | environment/default resolution | Optional Decision API mode override. |
| `--api-eval` | boolean | off | Include API evaluation where configured. |

Exit codes: `0` success; `2` usage error. Fatal errors may use the exit-0 fallback.

Example:

```sh
dg gate \
  --route file_select \
  --tool-class fs.write \
  --fork fk_example \
  --risk medium \
  --project dgate
```

### `dg close`

Close a fork with an outcome.

```text
dg close --fork <fork-id> [--outcome <outcome>] [--ok <0|1>] [--by <actor>] [--reason <text>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--fork` | string | **required** | Fork to close. |
| `--outcome` | string | none documented | Outcome label. |
| `--ok` | boolean-ish value | none documented | Success/failure value accepted by the command. |
| `--by` | string | none documented | Actor or closer identity. |
| `--reason` | string | none documented | Close reason. |

Exit codes: `0` success; usage/validation errors may exit `2`; fatal errors may use the exit-0 fallback.

Example:

```sh
dg close --fork fk_example --outcome ok --ok 1 --by lead --reason "Verification passed"
```

### `dg touch`

Refresh a fork's time-to-live / liveness state.

```text
dg touch --fork <fork-id> [--ttl-ms <milliseconds>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--fork` | string | **required** | Fork to refresh. |
| `--ttl-ms` | integer | none documented | New TTL in milliseconds. |

Exit codes: `0` success; fatal errors may use the exit-0 fallback.

Example:

```sh
dg touch --fork fk_example --ttl-ms 1800000
```

### `dg record`

Append an execution/telemetry event.

```text
dg record --route <route-id> --tool-class <class> --tool <tool> --ok <0|1> [options]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--route` | enum | **required** | Route decision point associated with the event. Valid values: `file_select`, `tool_select`, `retry_or_abort`, `delegate_swarm`. |
| `--tool-class` | string | **required** | Tool/action class. |
| `--tool` | string | **required** | Concrete tool name. |
| `--ok` | boolean-ish value | **required** | Whether the event succeeded. |
| `--weight` | number | none documented | Weight for learning/statistics. |
| `--is-retry` | boolean | off | Mark as retry. |
| `--conversation` | string | none documented | Conversation scope. |
| `--source` | enum | none documented | Event source. Full verified set: `hook`, `agy_stream`, `transcript`, `rest_api`, `cli`, `wrap`, `ttl_orphan`, `neon_backprop`. |
| `--target-hash` | string | none documented | Hash or target identity. |
| `--error` | string | none documented | Error classification/message. |
| `--step` | string/integer | none documented | Step identifier. |
| `--command` | string | none documented | Command being recorded. |
| `--dedupe` | string/boolean | none documented | Deduplication control/key. |
| `--fork` | string | none documented | Fork scope. |
| `--input-tokens` | integer | none documented | Input token count. |
| `--output-tokens` | integer | none documented | Output token count. |
| `--cache-read-tokens` | integer | none documented | Cache-read token count. |
| `--cache-write-tokens` | integer | none documented | Cache-write token count. |
| `--cost-usd` | number | none documented | Direct cost in USD. |
| `--cost-status` | enum | none documented | Cost measurement status. Valid values: `reported`, `estimated`. |
| `--project` | string | none documented | Project scope. |

Exit codes: `0` success; validation errors may exit `2`; fatal errors may use the exit-0 fallback.

Example:

```sh
dg record \
  --route tool_select \
  --tool-class shell.exec \
  --tool bash \
  --ok 1 \
  --source cli \
  --project dgate \
  --input-tokens 1200 \
  --output-tokens 300
```

### `dg attempt`

Record or advance an attempt for a fork.

```text
dg attempt --fork <fork-id> [--bump-gen]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--fork` | string | **required** | Fork whose attempt is advanced. |
| `--bump-gen` | boolean | off | Bump generation as well as attempt state. |

Exit codes: `0` success; fatal errors may use the exit-0 fallback.

Example:

```sh
dg attempt --fork fk_example --bump-gen
```

## 2. Dispatch and execution

### `dg dispatch`

Create an execution plan and, when allowed, dispatch work.

```text
dg dispatch --task-kind <kind> [--risk <low|medium|high>] [--repo <path>] [--roster <path>] [--db <path>] [--run-id <id>] [--task-file <path> | --brief-file <path>] [--idx <n>] [--active-explore <n>] [--active-coding <n>] [--role <role>] [--active-subleads <n>] [--max-subleads <n>] [--tree-active-coding <n>] [--after <dependency>] [--dry-run] [--context <text>] [--decision-api <off|shadow|on>] [--api-eval] [--require-worktree]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--task-kind` | enum | **required** | Task kind used for routing. Valid values: `explore_read`, `code_search`, `static_check`, `single_edit`, `multi_edit`, `test_or_deploy`, `swarm_fanout`. |
| `--risk` | string | none documented | Risk level used for routing/gating. |
| `--repo` | path | current repository/default resolution | Repository path. |
| `--roster` | path | roster resolution | Roster file. |
| `--db` | path | database precedence chain | Database path override; highest-precedence database input. |
| `--run-id` | string | none documented | Run identifier. |
| `--task-file` | path | none documented | Task file input. |
| `--brief-file` | path | required in strict mode when applicable | Brief file input. Strict mode can fail closed without it. |
| `--idx` | integer | none documented | Index within a task/brief file. |
| `--active-explore` | integer | none documented | Current active explore worker count. |
| `--active-coding` | integer | none documented | Current active coding worker count. |
| `--role` | string | none documented | Caller role. |
| `--active-subleads` | integer | none documented | Current active sublead count. |
| `--max-subleads` | integer | environment/default resolution | Maximum subleads for this planning call. |
| `--tree-active-coding` | integer | none documented | Active coding count across the worktree tree. |
| `--after` | string | none documented | Dependency/ordering constraint. |
| `--dry-run` | boolean | off | Plan without dispatching; dry-run database use is memory-only. |
| `--context` | string | none documented | Extra routing context. |
| `--decision-api` | `off\|shadow\|on` | environment/default resolution | Decision API mode override. |
| `--api-eval` | boolean | off | Include API evaluation where configured. |
| `--require-worktree` | boolean | off | Enforce isolated-worktree planning. This is the command that implements the flag shown on `route`. |
| `--help`, `--h` | boolean | off | Show command help. |

Exit codes: `0` success/plan emitted; `2` strict-mode block, invalid usage, worktree cap, missing required brief, or otherwise `!plan.ok`; fatal errors may use the exit-0 fallback.

Example:

```sh
dg dispatch \
  --task-kind multi_edit \
  --risk medium \
  --repo . \
  --brief-file ./brief.md \
  --require-worktree \
  --dry-run
```

### `dg dispatch-mode`

Show or set dispatch mode.

```text
dg dispatch-mode [--set <off|strict>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--set` | `off\|strict` | none; omit to inspect | Set dispatch mode. Invalid values are rejected as fatal by the engine but may hit the exit-0 fallback. |

Exit codes: intended success `0`; invalid input is a fatal error but can still surface as exit `0` because of the verified fallback contract. Inspect output rather than relying only on `$?`.

Example:

```sh
dg dispatch-mode
dg dispatch-mode --set strict
```

### `dg explore`

Launch or emulate an exploration worker.

```text
dg explore [prompt…] [--repo <path> | --project <name>] [--label <label>] [--bg] [--out <path>] [--cli <name>] [--model <model>] [--roster <path>] [--profile <name>] [--stall-ms <ms>] [--max-ms <ms> | --timeout-ms <ms>] [--hc-bin <path>] [--db <path>] [--dry-run] [--json]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| prompt positional | string | optional/normalized | Prompt passed to the exploration worker. |
| `--repo` | path | current repository/default resolution | Repository path. |
| `--project` | string | none documented | Project scope. |
| `--label` | string | none documented | Worker label used by live synchronization/dashboard grouping. |
| `--bg` | boolean | off | Run in background. |
| `--out` | path | none documented | Output path. |
| `--cli` | string | none documented | Worker CLI selection; unsupported values exit `2`. |
| `--model` | string | none documented | Model override. |
| `--roster` | path | roster resolution | Roster file. |
| `--profile` | string | none documented | Roster profile. |
| `--stall-ms` | integer | environment/default resolution | Stall watchdog threshold. |
| `--max-ms` | integer | none documented | Maximum runtime. |
| `--timeout-ms` | integer | none documented | Timeout alias/alternative. |
| `--hc-bin` | path | `hc` resolution/environment | hc binary override. |
| `--db` | path | database precedence chain | Database override. |
| `--dry-run` | boolean | off | Print/plan without starting the worker. |
| `--json` | boolean | off | Emit machine-readable JSON. |

Exit codes: `0` success; `2` bad `--cli` or usage error; child exit status is propagated when a child worker ran. Fatal errors may use the exit-0 fallback before child execution.

Example:

```sh
dg explore "Map the documentation surface without editing files" \
  --repo . \
  --label explore-docs \
  --dry-run \
  --json
```

### `dg wrap`

Run a command under dgate's watchdog, telemetry, and ownership wrapper.

```text
dg wrap --route <route-id> --tool-class <class> [--fork <fork-id>] [--parent-fork <fork-id>] [--role <role>] [--label <label>] [--source <source>] [--project <name>] [--require-artifact <path>] [--require-nonempty] [--require-stdout-nonempty] [--stall-ms <ms>] [--stall-action <action>] [--max-ms <ms>] [--heartbeat-ms <ms>] [--kill-grace-ms <ms>] [--expected-gen <n>] [--expected-attempt <n>] [--sanitize-env] [--allow-env <name>] [--usage-source <source>] [--retry <n>] [--retry-causes <list>] [--json] -- <command> [args…]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--route` | enum | **required** | Route decision point for telemetry and gate accounting. Valid values: `file_select`, `tool_select`, `retry_or_abort`, `delegate_swarm`. |
| `--tool-class` | string | **required** | Tool/action class. |
| `--fork` | string | none documented | Fork ownership. |
| `--source` | string | none documented | Event source; `wrap` is one verified source value. |
| `--project` | string | none documented | Project scope. |
| `--require-artifact` | path | none documented | Require an artifact to exist. |
| `--require-nonempty` | bool | off | Presence-only flag; requires the `--require-artifact <path>` file to be non-empty. |
| `--require-stdout-nonempty` | boolean | off | Fail if stdout is empty. |
| `--stall-ms` | integer | `DGATE_STALL_MS` if set; otherwise binary default | Silence duration before stall handling. |
| `--stall-action` | string | `DGATE_STALL_ACTION` if set; otherwise binary default | Action when stalled. |
| `--max-ms` | integer | none documented | Maximum child runtime. |
| `--heartbeat-ms` | integer | none documented | Heartbeat cadence. |
| `--kill-grace-ms` | integer | none documented | Grace period before forced termination. |
| `--expected-gen` | integer | none documented | Expected fork generation. |
| `--expected-attempt` | integer | none documented | Expected attempt number. |
| `--sanitize-env` | boolean | off | Sanitize child environment. |
| `--allow-env` | string | none documented | Environment variable allowed through sanitization; repeat if supported by parser. |
| `--usage-source` | string | `DGATE_USAGE_SOURCE` if set; otherwise binary default | Usage accounting source. |
| `--retry` | integer | `DGATE_WRAP_RETRY` if set; otherwise binary default | Retry count. |
| `--retry-causes` | list/string | `DGATE_WRAP_RETRY_CAUSES` if set; otherwise binary default | Retryable causes. |
| `--json` | boolean | off | Emit machine-readable JSON. |
| `--role` | string | none | Worker role (`lead`, `sublead`, `explore`, `coder`, `verifier`, `advisor`); persisted in `forks.metadata_json` for dashboard slotting and `dg stats --savings` attribution. |
| `--label` | string | none | Worker/step label; persisted in `forks.metadata_json` for dashboard slotting and retry/rework attribution. |
| `--parent-fork` | string | none | Root/parent fork ID linking child pipeline or step forks back to their parent fork in `forks.metadata_json`. |
| `--` | separator | required before child command | Ends wrapper flags and starts the child command. |

Important nuance: canonical worker roles are `lead`, `sublead`, `explore`, `coder`, `verifier`, and `advisor`; `wrap` persists `--role`, `--label`, and `--parent-fork` into `forks.metadata_json` as attribution and display metadata without rejecting unknown values. Treat role metadata as ownership/accounting metadata, not a safety gate.

Exit codes: missing child command exits `2`; otherwise the child process exit code is propagated. `DgError::Fatal` inside `wrap` exits `1`, unlike other commands where fatal errors may fall back to exit `0`.

Example:

```sh
dg wrap \
  --route tool_select \
  --tool-class shell.exec \
  --fork fk_example \
  --project dgate \
  --stall-ms 180000 \
  --require-stdout-nonempty \
  --json \
  -- sh -c 'printf "documentation check complete\n"'
```

### `dg send`

Send a message to a worker/address through the hc transport.

```text
dg send <address> <message…> [--attempts <n>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `<address>` | positional | **required** | hc/worker address. |
| `<message…>` | positional | **required** | Message text; positional message parts are normalized. |
| `--attempts` | integer | `3` | Number of confirmation attempts. |

Exit codes: `0` confirmed; `1` send remained unconfirmed after retries; `2` usage error; fatal errors may use the exit-0 fallback.

Example:

```sh
dg send worker@example "Please report current status" --attempts 3
```

### `dg suggest-sublead`

Suggest whether a sublead should be created.

```text
dg suggest-sublead [--project <name>] [--db <path>] [--active-workers <n>] [--max-subleads <n>] [--scopes <list>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--project` | string | none documented | Project scope. |
| `--db` | path | database precedence chain | Database override. |
| `--active-workers` | integer | none documented | Current worker count. |
| `--max-subleads` | integer | `DGATE_MAX_SUBLEADS` if set; otherwise binary default | Maximum sublead count. |
| `--scopes` | list/string | none documented | Scopes considered for split. |

Exit codes: `0` success; fatal errors may use the exit-0 fallback.

Example:

```sh
dg suggest-sublead --project dgate --active-workers 6 --max-subleads 2 --scopes docs,crates
```

### `dg suggest-session`

Suggest session shape/splitting from current coordination signals.

```text
dg suggest-session [--role <role>] [--door <door>] [--files <n>] [--same-domain] [--queued <n>] [--session-tasks <n>] [--session-turns <n>] [--compacted] [--consecutive-errors <n>] [--project <name>] [--db <path>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--role` | string | none documented | Role being evaluated. |
| `--door` | string | none documented | Merge danger/door classification. |
| `--files` | integer | none documented | Count of files involved, not a file list or path. |
| `--same-domain` | boolean | off | Presence-only same-domain signal; omit when false. Never pass a separate `0`/`1` value. |
| `--queued` | integer/count | none documented | Queued-task signal. |
| `--session-tasks` | integer | none documented | Tasks in current session. |
| `--session-turns` | integer | none documented | Conversation/tool turns in session. |
| `--compacted` | boolean | off | Presence-only compaction signal; omit when false. Never pass a separate `0`/`1` value. |
| `--consecutive-errors` | integer | none documented | Consecutive error count. |
| `--project` | string | none documented | Project scope. |
| `--db` | path | database precedence chain | Database override. |

Exit codes: `0` success; fatal errors may use the exit-0 fallback.

Example:

```sh
dg suggest-session --role lead --door two-way --files 3 --same-domain --queued 3 --session-tasks 2 --session-turns 18 --project dgate
```

## 3. Pipeline and merge

### `dg pipeline`

Manage and run fork pipelines. This is a two-stage command family.

#### `dg pipeline init`

```text
dg pipeline init --fork <fork-id> --brief <path> --branch <branch> [--worktree <path>] [--scope <scope>] [--max-reworks <n>] [--coder-model <model>] [--verifier-model <model>] [--explore-model <model>] [--skip-explore] [--with-explore] [--state-dir <path>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--fork` | string | **required** | Fork identity. |
| `--brief` | path | **required** | Brief file. |
| `--branch` | string | **required** | Branch name. |
| `--worktree` | path | none documented | Worktree path. |
| `--scope` | string | none documented | Scope descriptor. |
| `--max-reworks` | integer | none documented | Rework limit before escalation. |
| `--coder-model` | string | `HERDR_CODER_MODEL`/binary default | Coder model. |
| `--verifier-model` | string | `HERDR_VERIFIER_MODEL`/binary default | Verifier model. |
| `--explore-model` | string | `HERDR_EXPLORE_MODEL`/binary default | Explore model. |
| `--skip-explore` | boolean | off, with parser quirk | Prefer `--skip-explore=1`; do not leave as final bare token. |
| `--with-explore` | boolean | off, with parser quirk | Prefer `--with-explore=1`; do not leave as final bare token. |
| `--state-dir` | path | `.herdr/pipelines` conventional location | Pipeline state directory. |

#### `dg pipeline step`

```text
dg pipeline step --fork <fork-id> --event <coder-ok|coder-fail|verdict|g3-pass|g3-fail> [--head <sha>] [--verdict-file <path>] [--pr <number-or-url>] [--reason <text>] [--stalled] [--context-map <map>] [--state-dir <path>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--fork` | string | **required** | Fork identifier whose pipeline state is advanced. |
| `--event` | string | **required** | Pipeline event/transition trigger (`coder-ok\|coder-fail\|verdict\|g3-pass\|g3-fail`). |
| `--head` | sha | none documented | Observed HEAD SHA. |
| `--verdict-file` | path | none documented | Verifier verdict JSON. |
| `--pr` | string/integer | none documented | Pull request identifier. |
| `--reason` | string | none documented | Transition or escalation reason. |
| `--stalled` | boolean | off | Mark stalled state. |
| `--context-map` | string/path | none documented | Additional context map input. |
| `--state-dir` | path | `.herdr/pipelines` | Pipeline state directory override. |

#### `dg pipeline status`

```text
dg pipeline status --fork <fork-id> [--state-dir <path>]
```

`status` requires `--fork <fork-id>` and accepts the shared state-location override. Use `dg pipeline status --fork <fork-id>` and inspect the state JSON if machine consumption is needed.

#### `dg pipeline run`

```text
dg pipeline run --fork <fork-id> [--max-steps <n>] [--repo <path>] [--state-dir <path>] [--dry-run]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--fork` | string | **required** | Fork identifier whose pipeline state machine is driven. |
| `--max-steps` | integer | `20` | Maximum automatic transitions in one run. |
| `--repo` | path | current repository/default resolution | Repository path. |
| `--state-dir` | path | `.herdr/pipelines` | Pipeline state directory override. |
| `--dry-run` | boolean | off | Simulate without writing pipeline state. |

Exit codes for the family: `0` success; `1` operational failure; `2` usage error; `3` fail-closed verification/escalation. Fatal errors may use the exit-0 fallback before pipeline execution.

Example:

```sh
dg pipeline init \
  --fork fk_example \
  --brief ./brief.md \
  --branch feat/example \
  --worktree ./worktree-example \
  --coder-model coder-default \
  --verifier-model verifier-default \
  --skip-explore=1

dg pipeline status --fork fk_example
dg pipeline run --fork fk_example --repo . --max-steps 20 --dry-run
```

### `dg merge-train`

Coordinate merge-train behavior for a pull request.

```text
dg merge-train --pr <number-or-url> [--repo <path>] [--ci-label <label>] [--max-reruns <n>] [--worktree <path>] [--poll-interval-ms <ms>] [--timeout-ms <ms>] [--dry-run]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--pr` | string/integer | **required** | Pull request identifier. |
| `--repo` | path | current repository/default resolution | Repository path. |
| `--ci-label` | string | none documented | CI label used by merge train. |
| `--max-reruns` | integer | none documented | Maximum rerun count. |
| `--worktree` | path | none documented | Worktree used for train operations. |
| `--poll-interval-ms` | integer | none documented | Poll cadence. |
| `--timeout-ms` | integer | none documented | Overall timeout. |
| `--dry-run` | boolean | off | Simulate without mutating external state. |

Exit codes: `0` success; `1` operational/merge-train failure; `2` when invoked by/for a blocked sublead path or usage error. Fatal errors may use the exit-0 fallback.

Example:

```sh
dg merge-train --pr 123 --repo . --ci-label merge-train --max-reruns 2 --poll-interval-ms 30000 --timeout-ms 1800000 --dry-run
```

## 4. Verification and backpropagation

### `dg backprop`

Apply verifier feedback to fork state and learning memory.

```text
dg backprop --fork <fork-id> [--penalty <n>] [--reason <text>] [--verdict-file <path>] [--expected-head <sha>] [--max-reworks <n>] [--caller-model <model>] [--coder-model <model>] [--producer-model <model>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--fork` | string | **required** | Fork receiving feedback. |
| `--penalty` | number/integer | none documented | Penalty applied for negative feedback. |
| `--reason` | string | none documented | Feedback reason. |
| `--verdict-file` | path | none documented | Verifier JSON verdict. |
| `--expected-head` | sha | none documented | HEAD expected by the orchestrator. |
| `--max-reworks` | integer | none documented | Rework limit. |
| `--caller-model` | string | none documented | Calling/lead model. |
| `--coder-model` | string | `HERDR_CODER_MODEL`/binary default | Producer/coder model. |
| `--producer-model` | string | none documented | Explicit producer model for same-family checks. |

Exit codes: `0` success; `2` usage error; `3` fail-closed verification outcome, including rework/fail verdicts, HEAD mismatch, or same-model-family rejection. Fatal errors may use the exit-0 fallback.

Example:

```sh
dg backprop \
  --fork fk_example \
  --verdict-file ./verdict.json \
  --expected-head 0123456789abcdef0123456789abcdef01234567 \
  --caller-model verifier-example \
  --coder-model coder-example \
  --max-reworks 2
```

### `dg retro`

Generate a retrospective artifact for a fork.

```text
dg retro --fork <fork-id> [--out <path>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--fork` | string | **required** | Fork to summarize. |
| `--out` | path | none documented | Output file/path. |

Exit codes: `0` success; fatal errors may use the exit-0 fallback.

Example:

```sh
dg retro --fork fk_example --out ./retro.md
```

## 5. Checkpoints and cleanup

### `dg checkpoint`

Create, verify, or restore a SHA-256 checkpoint.

#### `dg checkpoint create`

```text
dg checkpoint create --worktree <path> --run-id <id> [--repo <path>] [--name <name>] [--checkpoint-root <path>]
```

#### `dg checkpoint verify`

```text
dg checkpoint verify --dir <path> [--checkpoint-root <path>]
```

#### `dg checkpoint restore`

```text
dg checkpoint restore --dir <path> --target <path> [--checkpoint-root <path>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--worktree` | path | required for `create` | Worktree to checkpoint. |
| `--run-id` | string | required for `create` | Run identifier. |
| `--repo` | path | current repository/default resolution | Repository path. |
| `--name` | string | none documented | Checkpoint name. |
| `--checkpoint-root` | path | conventional checkpoint root | Override checkpoint storage root. |
| `--dir` | path | required for `verify`/`restore` | Checkpoint directory/input. |
| `--target` | path | required for `restore` | Restore destination. |

Exit codes: `0` success; `1` create/verify/restore operational or verification failure; `2` unknown checkpoint subcommand or usage error. Fatal errors may use the exit-0 fallback.

Example:

```sh
dg checkpoint create --worktree ./worktree-example --repo . --run-id run_example --name before-remove
dg checkpoint verify --dir ./checkpoint-example
```

### `dg worktree remove`

Remove a git worktree only after checkpoint verification passes.

```text
dg worktree remove --worktree <path> [--repo <path>] [--run-id <id>] [--name <name>] [--checkpoint-root <path>] [--force]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--worktree` | path | **required** | Worktree path to remove. |
| `--repo` | path | current repository/default resolution | Repository path. |
| `--run-id` | string | none documented | Optional run identifier used to select the relevant checkpoint. |
| `--name` | string | none documented | Checkpoint name. |
| `--checkpoint-root` | path | conventional checkpoint root | Override checkpoint root. |
| `--force` | boolean | off | Passed only to `git worktree remove`; **does not bypass** the checkpoint gate. |

Exit codes: `0` success; checkpoint safety refusal exits `4`; other operational failures may pass through the underlying exit path; usage errors exit `2`. `--force` never bypasses exit `4` when the checkpoint does not verify.

Example:

```sh
dg worktree remove --worktree ./worktree-example --repo . --name before-remove
```

### `dg reconcile`

Reconcile persistent state with current worker/worktree reality.

```text
dg reconcile [--db <path>] [--json]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--db` | path | database precedence chain | Database override. |
| `--json` | boolean | off | Emit machine-readable JSON. |

Exit codes: `0` success; fatal errors may use the exit-0 fallback.

Example:

```sh
dg reconcile --json
```

### `dg settle-orphans`

Settle orphaned worker/fork state.

```text
dg settle-orphans [--no-hc]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--no-hc` | boolean | off, with parser quirk | Avoid hc interaction. Prefer `--no-hc=1`; do not leave as the final bare token. |

Exit codes: `0` success; fatal errors may use the exit-0 fallback.

Example:

```sh
dg settle-orphans --no-hc=1
```

### `dg reap`

Remove stale worker terminals/processes.

```text
dg reap [--minutes <n>] [--role <role>] [--owner <owner>] [--dry-run]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--minutes` | integer | `30` | Age threshold in minutes. |
| `--role` | string | none documented | Restrict by role. |
| `--owner` | string | required when reaping subleads | Owner scope. A sublead reap without `--owner` exits `2`. |
| `--dry-run` | boolean | off | Report what would be reaped without removing it. |

Exit codes: `0` success; `2` hc removal failure or invalid sublead scope; fatal errors may use the exit-0 fallback, including some missing-`hc` cases.

Example:

```sh
dg reap --minutes 30 --dry-run
```

### `dg compact`

Compact event history in the database.

```text
dg compact [--max-events <n>] [--days <n>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--max-events` | integer | `50000` | Maximum retained event count. |
| `--days` | integer | `30` | Retention window in days. |

Exit codes: `0` success; fatal errors may use the exit-0 fallback.

Example:

```sh
dg compact --max-events 50000 --days 30
```

## 6. Monitoring, analytics, and footprint

### `dg stats`

Inspect cost, timing, outcome, and Substitution Paradox net-savings statistics.

```text
dg stats [--cost] [--timing] [--savings] [--sublead-wake-tokens <n>] [--project <name>] [--fork <fork-id>] [--days <n>] [--db <path>] [--json]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--cost` | boolean | on when no section flag is given | Include cost statistics (enforces invariant C-1: unknown or unpriced token events suppress `total_usd_display`). |
| `--timing` | boolean | on when no section flag is given | Include interval-union timing statistics. |
| `--savings` | boolean | off (opt-in) | Include Substitution Paradox net-token accounting: factual `C_introduced` overhead (`decision_api`, `explore_workers`, `verification_gates`, `rework_and_retry`, `failed_or_rerouted_waste`, `unattributed_wrap`) versus cohort-gated `C_removed` levers (`sharp_fast_path`, `pipeline_zero_token`, `explore_anchor_skip`, and informational `pi_edg_ccs` nested-call count). |
| `--sublead-wake-tokens` | integer | none (opt-in calibration, `>= 0`) | Explicit per-wake token baseline for `pipeline_zero_token` when fewer than 5 measured `role=sublead` runs exist. |
| `--project` | string | none documented | Project filter (also enables scanning `.herdr/pipelines/*.json` under the project directory when `--savings` is set). |
| `--fork` | string | none documented | Fork filter. |
| `--days` | integer | `14` | Lookback window. |
| `--db` | path | database precedence chain | Database override. |
| `--json` | boolean | off | Emit machine-readable JSON. |

Exit codes: `0` success; `2` invalid integer or negative `--sublead-wake-tokens`; fatal errors may use the exit-0 fallback. The command always uses a read-only database connection (`PRAGMA query_only = ON`) and never mutates state.

Example:

```sh
dg stats --days 7 --cost --timing --project dgate
dg stats --days 14 --savings --project . --json
```

### `dg report`

Generate a report for recent orchestration activity.

```text
dg report [--days <n>] [--project <name>] [--out <path>] [--repo <path>] [--db <path>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--days` | integer | none documented | Lookback window. |
| `--project` | string | none documented | Project filter. |
| `--out` | path | none documented | Output path. Must satisfy the built-in output-path allowlist. |
| `--repo` | path | current repository/default resolution | Repository path. |
| `--db` | path | database precedence chain | Database override. |

Exit codes: `0` success; `2` output path rejected by the allowlist or usage error; fatal errors may use the exit-0 fallback.

Example:

```sh
dg report --days 7 --project dgate --repo . --out ./dgate-report.md
```

### `dg footprint`

Scan or show filesystem/worker footprints. This is a two-stage command family.

#### `dg footprint scan`

```text
dg footprint scan [--roots <paths>] [--since-min <n>] [--max-new <n>] [--no-workers]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--roots` | list/string | none documented | Roots to scan. |
| `--since-min` | integer | none documented | Only include entries newer than this many minutes. |
| `--max-new` | integer | none documented | Maximum new entries. Supported by the binary although omitted from top-level help. |
| `--no-workers` | boolean | off | Exclude worker processes/surfaces. |

#### `dg footprint show`

```text
dg footprint show [--since <duration>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--since` | duration | `2h` | Lookback window. |

Exit codes: `0` success; usage errors may exit `2`; fatal errors may use the exit-0 fallback.

Example:

```sh
dg footprint scan --roots . --since-min 120 --max-new 100
dg footprint show --since 2h
```

### `dg todo-location`

Show, set, or clear the repository's TODO-path specification.

```text
dg todo-location [--repo <path>]
dg todo-location [--repo <path>] -- show
dg todo-location [--repo <path>] -- clear
dg todo-location [--repo <path>] -- <spec>
```

| Argument/flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `show` | post-`--` mode token | optional | Show current specification; omitting it also shows the current registration. |
| `clear` | post-`--` mode token | required when clearing | Clear current specification. |
| `<spec>` | post-`--` value | required when setting | Specification written to `.herdr/todo-path`; see [configuration schemas](./configuration-schemas.md). |
| `--repo` | path | `DG_REPO` if set; otherwise current repository/default resolution | Repository path. |

The `--` separator is required before `<spec>`, `show`, or `clear` because the shared CLI parser routes post-`--` tokens to `args.rest`. A bare positional token before `--` exits `2` as an unexpected positional argument.

Exit codes: `0` success; `2` validation/usage error. Fatal errors may use the exit-0 fallback, including some unwritable clear operations.

Example:

```sh
dg todo-location --repo .
dg todo-location --repo . -- show
dg todo-location --repo . -- "TODO.md"
dg todo-location --repo . -- clear
```

### `dg serve`

Run the local web dashboard/API server.

```text
dg serve [--port <n>] [--repo <path>] [--db <path>] [--poll-ms <ms>] [--scope-tabs <n>] [--public-origin <url>] [--cf-access-team <team>] [--cf-access-aud <aud>] [--cf-access-email <email>] [--auto-wake] [--auto-wake-idle-secs <n>] [--auto-wake-solo-secs <n>] [--auto-wake-cooldown-secs <n>] [--auto-wake-max <n>] [--auto-wake-state <path>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--port` | integer | `4747` | Loopback listen port. |
| `--repo` | path | current repository/default resolution | Repository path. |
| `--db` | path | database precedence chain | Database override. |
| `--poll-ms` | integer | `1500`, clamped to `500..10000` | Snapshot polling cadence. |
| `--scope-tabs` | integer | `4` | Number of scope tabs. |
| `--public-origin` | URL | none documented | External/public origin used in generated links. |
| `--cf-access-team` | string | `DGATE_CF_ACCESS_TEAM` if set | Cloudflare Access team. CLI flag wins over env. |
| `--cf-access-aud` | string | `DGATE_CF_ACCESS_AUD` if set | Cloudflare Access audience. CLI flag wins over env. |
| `--cf-access-email` | string | `DGATE_CF_ACCESS_EMAIL` if set | Expected Cloudflare Access email. CLI flag wins over env. |
| `--auto-wake` | boolean | off | Enable auto-wake. |
| `--auto-wake-idle-secs` | integer | `60` | Idle threshold. |
| `--auto-wake-solo-secs` | integer | `180` | Solo threshold. |
| `--auto-wake-cooldown-secs` | integer | `300`, valid range `30..86400` | Cooldown between wake actions. |
| `--auto-wake-max` | integer | `3`, valid range `1..20` | Maximum automatic wake actions. |
| `--auto-wake-state` | path | `DGATE_WAKE_STATE_FILE` if set | Auto-wake persistence file. |

Server contract:

- Binds to `127.0.0.1` only.
- GET routes: `/`, `/index.html`, `/api/snapshot`, `/api/footprint`, `/api/tasks?repo=&todo=`, `/api/stream`, `/api/lead/screen`, `/api/notify`.
- POST routes: `/api/tasks/location`, `/api/lead/send`, `/api/lead/attach`, `/api/footprint/scan`, `/api/wake/toggle`, `/api/wake/now`.
- Unknown GET/POST routes return `404`; unsupported methods return `405`.
- `POST /api/tasks/location` is the only write path that directly writes `.herdr/todo-path`.
- Cloudflare Access validation uses RS256 JWT claims including issuer, audience, expiry, not-before, and email; loopback bypass exists for local use.

Exit codes: intended success `0`; bind failure is internally fatal but can surface as exit `0` with the fallback warning. Operators should check stderr and probe the port rather than relying only on `$?`.

Example:

```sh
dg serve --repo . --port 4747 --poll-ms 1500
```

### `dgate-tui`

Terminal dashboard for live state.

```text
dgate-tui [--watch|-w [path]] [--watch-db|--db <path>] [--repo|--project <value>] [--all|-a] [--demo] [--snapshot] [--cols <n>] [--rows <n>] [--time <seconds>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--watch`, `-w` | optional path | none documented | Watch a path/session. |
| `--watch-db`, `--db` | path | core database resolution | Database to read. Always opened read-only. |
| `--repo`, `--project` | string | none documented | Repository/project filter. |
| `--all`, `-a` | boolean | off | Show all scopes. |
| `--demo` | boolean | off | Use demonstration data. |
| `--snapshot` | boolean | off | Render one snapshot rather than interactive mode. |
| `--cols` | integer | `140` | Terminal columns for snapshot/layout. |
| `--rows` | integer | `40` | Terminal rows for snapshot/layout. |
| `--time` | number | `10.0` | Time window/control. |
| `--help`, `-h` | boolean | off | Print help and exit `0`. |

Keys: `q`, `Q`, or the Korean IME alias `ㅂ` quit; Ctrl+C exits; `a`/`A` and `r`/`R` invoke documented actions; left/right arrows change focus; `Tab` and `Shift+Tab` move between panes; number keys `1` through `4` select compact tabs. Event polling is 100 ms; data refresh is 2000 ms.

Exit codes: `0` success/help; `2` bad flag or interactive launch without a TTY; `1` terminal initialization/rendering failure.

Example:

```sh
dgate-tui --demo --snapshot --cols 140 --rows 40 --time 10.0
```

### `dgate-gui`

Desktop GUI dashboard.

```text
dgate-gui [--db <path>] [--repo <path>] [--roster <path>] [--poll-ms <ms>] [--watch-only] [--demo]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--db` | path | core database resolution | Database to read. |
| `--repo` | path | current repository/default resolution | Repository path. |
| `--roster` | path | roster resolution | Roster file. |
| `--poll-ms` | integer | `2000`, minimum `100` | Refresh cadence. |
| `--watch-only` | boolean | off | Watch without interactive control. |
| `--demo` | boolean | off | Use demonstration data. |
| `--help`, `-h` | boolean | off | Print help and exit `0`. |

Window and controls: initial size 1240×780, minimum 640×480; `Tab`/`Shift+Tab` cycle focus, `Enter` opens/closes detail, `Esc` closes detail, and `Space` pauses. Controls include live/demo toggle, refresh, pause, control enablement, and a two-step worker interruption confirmation.

Important integration caveat: the GUI invokes the binary name `hc` directly and does not honor `HC_BIN`. Put `hc` on `PATH` before launching it.

Exit codes: `0` success/help; `2` bad flag.

Example:

```sh
dgate-gui --repo . --poll-ms 2000 --watch-only
```

## 7. Setup and hooks

### `dg setup`

Inspect or initialize the local dgate environment.

```text
dg setup [--check] [--json] [--yes] [--force] [--repo <path>]
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--check` | boolean | off | Read-only environment report. Non-TTY execution also uses read-only behavior. |
| `--json` | boolean | off | Emit camelCase `EnvironmentReport` JSON. Wins over `--check`; writes nothing. |
| `--yes` | boolean | off | Non-interactive setup acceptance. Preserves a valid existing roster. |
| `--force` | boolean | off | With `--yes`, overwrite an existing roster. |
| `--repo` | path | current repository/default resolution | Repository in which repo-local hooks/contracts are installed. |
| `--help` | boolean | off | Print usage and exit `0`. |

Only `check`, `json`, `yes`, `force`, `repo`, and `help` are accepted; unknown flags exit `2`.

Behavior:

- `--json` performs zero writes.
- `--check`, or any non-TTY invocation without wizard capability, produces a read-only report.
- A TTY invocation without `--check` runs the wizard: roster write, skill symlinks, repo hooks, and contracts block.
- `--yes` preserves a valid existing roster. Use `--yes --force` only when replacement is intended.

Exit codes: `0` success; `2` unknown/invalid flags. Fatal errors may use the exit-0 fallback.

Example:

```sh
dg setup --check --json
```

### `dg hook`

Run the agent hook surface.

```text
dg hook --guard
dg hook --collect
```

| Flag | Type | Default / requirement | Meaning |
|---|---:|---|---|
| `--guard` | boolean | one mode required | Evaluate a PreToolUse-style guard from stdin JSON. |
| `--collect` | boolean | one mode required | Collect a PostToolUse-style event from stdin JSON. |

Exit codes: always `0` by design. Hook failure is fail-open and emits `{}` or a permissive result so a broken hook does not deadlock a session. Do not use exit code alone as proof that a guard approved an action; inspect the JSON payload.

Example:

```sh
printf '%s\n' '{"tool":"shell","command":"printf safe"}' | dg hook --guard
```

## Database path precedence

Every command that accepts `--db` resolves the database in this order:

1. `--db`
2. `DGATE_DB_PATH`
3. `DECISION_ORCHESTRATOR_DB_PATH`
4. `GEMINI_TRICK_DB_PATH`
5. `$XDG_STATE_HOME/dgate/decision.db`
6. `~/.local/state/dgate/decision.db`

See [environment-variables.md](./environment-variables.md) for the full catalog.
