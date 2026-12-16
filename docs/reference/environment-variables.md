[Docs Hub](../README.md)

# Environment Variables Reference

This is the authoritative catalog of environment variables read by the Rust v2 `dg` runtime, its installer/helper integrations, and the surfaces that share its configuration. Related references: [CLI reference](./cli-reference.md), [exit codes](./exit-codes.md), [configuration schemas](./configuration-schemas.md), [troubleshooting](./troubleshooting.md), and the [architecture explanation](../explanation/architecture-and-mental-model.md).

## Reading this reference

- **CLI flags beat environment variables** whenever a command exposes an equivalent flag.
- **Explicit paths beat discovery paths**; discovery then falls back to XDG locations, then to home-directory conventions.
- Empty or whitespace-only values are usually treated as unset. Where parsing differs, the variable entry says so.
- `dgate-tui` and `dgate-gui` read **no dgate-specific environment variables** in v2. They receive database/repository/roster inputs through CLI flags. In particular, `dgate-gui` invokes the literal program name `hc` and does not honor `HC_BIN`.
- Do not confuse compile-time Rust constants with environment variables. `HC_LS_TIMEOUT_MS`, `HC_READ_TIMEOUT_MS`, `HC_MAX_BUFFER_BYTES`, `HC_WAIT_MAX_ROUNDS`, and `HC_WAIT_TIMEOUT_SECS` are fixed constants in the source, not user-tunable environment variables.

## 1. Database and storage

### Database path precedence

Commands that accept `--db` resolve the SQLite database in this exact order:

1. `--db <path>` (or `--watch-db <path>` on `dgate-tui`)
2. `DGATE_DB_PATH`
3. `DECISION_ORCHESTRATOR_DB_PATH` (legacy alias)
4. `GEMINI_TRICK_DB_PATH` (legacy alias)
5. `$XDG_STATE_HOME/dgate/decision.db` when `XDG_STATE_HOME` is set and non-empty
6. `~/.local/state/dgate/decision.db`

| Variable | Type | Default when unset | Used by | Meaning and exact behavior |
|---|---|---|---|---|
| `DGATE_DB_PATH` | filesystem path | XDG/home fallback | `dg` commands that open the SSOT database | Highest-precedence environment override for the SQLite decision database. |
| `DECISION_ORCHESTRATOR_DB_PATH` | filesystem path | unset | `dg` database resolution | Legacy alias retained for compatibility. Lower precedence than `DGATE_DB_PATH`. Prefer migrating to `DGATE_DB_PATH`. |
| `GEMINI_TRICK_DB_PATH` | filesystem path | unset | `dg` database resolution | Older legacy alias retained for compatibility. Lowest-precedence database environment variable. Prefer migrating to `DGATE_DB_PATH`. |
| `XDG_STATE_HOME` | directory path | unset | database path and auto-wake state defaults | Base directory for persistent state. If set and non-empty, the default database is `$XDG_STATE_HOME/dgate/decision.db` and the default auto-wake state file is `$XDG_STATE_HOME/dgate/lead-wake.json`. |
| `XDG_CONFIG_HOME` | directory path | unset | roster discovery | Base directory for global configuration. If set and non-empty, the global roster is `$XDG_CONFIG_HOME/herdr-quad/roster.json`; otherwise it is `~/.config/herdr-quad/roster.json`. |

Notes:

- `dg dispatch --dry-run` intentionally uses an in-memory rehearsal database unless an explicit database path is supplied. It does not create or contaminate the user's normal database.
- The historical `herdr-quad` directory name is a v1 codename that remains part of the stable on-disk configuration path. It is not evidence that the old Node implementation is still active.

## 2. Optional Decision API

The Decision API is optional. The default is fully local EWMA statistics with no network I/O and no API cost.

| Variable | Type | Default when unset | Valid values / parsing | Meaning |
|---|---|---|---|---|
| `DECISION_API` | mode string | `off` | `off`, `shadow`, `on` | Selects external decision evaluation. Anything other than the three exact values resolves to `off`. `--decision-api` on `dg route`/`dg dispatch` overrides this variable for that invocation. |
| `GEMINI_DECISION_API_KEY` | secret string | unset | non-empty secret | Primary Google Decision API key. If both primary and fallback (`TYPESAFE_API_KEY`/`JEV_API_KEY`) keys are missing or blank, requested `shadow` or `on` modes are downgraded to `off`; no request is made and no cost is incurred. |
| `DECISION_API_BASE_URL` | URL | `https://generativelanguage.googleapis.com` | URL; trailing slashes removed | Endpoint base for the primary decisions REST API (`/v1beta/decisions`). Authentication is sent only in the `x-goog-api-key` header, never in a URL query string. |
| `DECISION_API_MODEL` | model name | `gemini-decision-2` | non-empty string | Primary decision model identifier. Blank values fall back to the default model. |
| `DECISION_API_TIMEOUT_MS` | integer milliseconds | `3000` | integer prefix; clamped to `50..30000` | Network timeout for a primary decision request. Values outside the range are clamped; unparseable values use the default. |
| `TYPESAFE_API_KEY` | secret string | unset | non-empty secret | Optional TypeSafe Jev fallback API key (`JEV_API_KEY` accepted as alias). Sent only in the `Authorization: Bearer` header. Automatically used when primary fails (HTTP error, 429/402, timeout, invalid response), or directly if primary key is unset. |
| `DECISION_API_FALLBACK_BASE_URL` | URL | `https://api.typesafe.ai/v1/systemone` | URL; trailing slashes removed | Endpoint URL/base for the TypeSafe Jev fallback API (`/v1/systemone`). |
| `DECISION_API_FALLBACK_MODEL` | model name | `jev-latest` | non-empty string | Fallback decision model identifier. Blank values fall back to `jev-latest`. |
| `DECISION_API_FALLBACK_TIMEOUT_MS` | integer milliseconds | inherits `DECISION_API_TIMEOUT_MS` | integer prefix; clamped to `50..30000` | Network timeout for the fallback decision request. |

Security contract:

- Never commit the API key or print it in shell output. The runtime redacts secrets in outbound context and error strings, but shell history and logs are outside the process boundary.
- `shadow` records a comparison without applying the API decision. `on` can apply the API decision only after immutable hard guards pass; it cannot override `requires_write=true`, medium/high risk, or forced split.
- `basis=measured` normally skips the API in `on` mode unless the command explicitly requests an API evaluation probe.

## 3. Guard, role, and ownership variables

These variables are normally set by the orchestrator or by `dg wrap` for the child process. They are interpreted by `.agents/hooks.json` guard/collect hooks and by backpropagation checks. They are not a complete operating-system sandbox.

| Variable | Type | Default when unset | Exact behavior |
|---|---|---|---|
| `HERDR_ROLE` | role string | unset | Identifies the logical role (`lead`, `sublead`, `explore`, `coder`, `verifier`, `advisor`, and pipeline variants). `sublead` receives merge and backprop restrictions; non-lead roles are excluded from the lead explore warning. Unknown values are not automatically rejected everywhere, so use canonical role spellings. |
| `HERDR_READONLY` | boolean-like string | unset | Exactly `1` enables the fail-closed read-only guard. The guard denies write/edit/delegation tools and non-whitelisted shell commands; malformed hook input is denied rather than allowed. |
| `DECISION_READONLY` | boolean-like string | unset | Exactly `1` suppresses database writes in `dg hook --collect`, even when `HERDR_DB_WRITE=1` is present. |
| `HERDR_DELEGATE_MODE` | mode string | unset | Exactly `hc` makes the guard deny built-in delegation tool names (`invoke_subagent`, `manage_subagents`, `swarm`) so delegation must go through the external `hc` channel. Other values do not enable this hard channel rule. |
| `HERDR_MERGE_GATE` | boolean-like string | unset | Exactly `1` makes merge/publish commands fail closed unless a fresh advisor pass artifact exists in `.herdr/verify/advisor-pass*` within the 30-minute validity window. It covers `gh pr merge` and direct pushes to `main`/`master`; it is intentionally an operator-installed enforcement, not something the lead should self-attach. |
| `HERDR_DB_WRITE` | boolean-like string | unset | Exactly `1` allows `dg hook --collect` to write collected events to the database. Without it, collection is a no-op even though the hook still returns `{}`. |
| `HERDR_CONVERSATION` | conversation/terminal identifier | unset | Logical ownership identity used by hooks, fork metadata, and sublead backprop checks. A sublead cannot backpropagate into a fork owned by a different conversation. |
| `HERDR_FORK_ID` | fork identifier | unset for a manually launched shell | Fork identity injected into the environment of a child launched through `dg wrap --fork <id>`. It helps worker processes and process-table scanning associate output with the fork. |
| `HERDR_ROSTER_PATH` | filesystem path | unset | Highest-precedence roster environment override. Full roster precedence is `--roster` > `HERDR_ROSTER_PATH` > `<repo>/.herdr/roster.json` > `$XDG_CONFIG_HOME/herdr-quad/roster.json` or `~/.config/herdr-quad/roster.json` > built-in defaults. |

Important boundary: these variables steer policy only when the corresponding hook is actually installed and invoked. Setting `HERDR_READONLY=1` in a shell without a PreToolUse hook does not make the operating system read-only.

## 4. Wrap, limits, and lead-hint variables

### `dg wrap` runtime defaults

| Variable | Type | Default when unset | Valid values / parsing | Meaning |
|---|---:|---|---|---|
| `DGATE_STALL_MS` | integer milliseconds | `300000` (5 minutes) | non-negative integer | Default silence threshold for `--stall-ms`. Invalid or negative values fall back to `300000`. The explicit `--stall-ms` flag wins. |
| `DGATE_STALL_ACTION` | enum | `kill` | `kill`, `warn` | Default action after the silence threshold. Invalid values are usage errors (exit `2`). The explicit `--stall-action` flag wins. |
| `DGATE_WRAP_RETRY` | integer count | `1` | `0..5` after final parsing | Default automatic retry count. The final effective value outside `0..5` is a usage error. Retries are skipped for fallback/no-database cases and only run for causes listed in `DGATE_WRAP_RETRY_CAUSES` or `--retry-causes`. |
| `DGATE_WRAP_RETRY_CAUSES` | comma-separated failure causes | `transient_network,no_result` | any valid `FailureCause` names | Default retry allowlist. Valid names are `ok_pass`, `transient_network`, `tool_error`, `max_turns`, `no_result`, `artifact_missing`, `gate_fail`, `stall`, `timeout`, `config_error`, and `interrupted`; stall and timeout are deliberately absent from the default. |
| `DGATE_USAGE_SOURCE` | enum | `auto` | `auto`, `pi`, `devin`, `agy`, `claude`, `codex`, `none`, `off` | Selects token/cost collection. `auto` detects the child CLI from argv, including common shell wrappers; `none`/`off` disables collection. Invalid values are usage errors. |
| `DGATE_PRICING_FILE` | filesystem path | `~/.config/herdr-quad/pricing.json` | path to pricing JSON | Overrides the per-token pricing table used to estimate worker cost. Missing prices mean `unknown` cost, never a disguised `$0` cost. See [configuration schemas](./configuration-schemas.md#pricingjson). |

### Resource and concurrency limits

| Variable | Type | Default when unset | Exact behavior |
|---|---:|---|---|
| `DGATE_MAX_WORKTREES` | integer count | value from `.herdr/limits.json`, otherwise `5` | Overrides the maximum number of extra git worktrees (the main checkout is not counted). Used by the resource guard and dispatch. Invalid/unparseable values are ignored. |
| `DGATE_MAX_SUBLEADS` | integer count | `2` | Supplies the sublead concurrency cap when `--max-subleads` is absent. Effective values are clamped to `2..4` by dispatch and sublead suggestion logic. |

### Lead explore warning

The guard can emit a soft warning when a lead performs many direct read/search operations instead of delegating bounded exploration. This is advisory output, not a hard block.

| Variable | Type | Default when unset | Exact behavior |
|---|---|---|---|
| `DGATE_EXPLORE_WARN` | boolean-like string | warning enabled | Exactly `0` disables the soft warning. The warning is also suppressed for read-only sessions, subleads, and non-lead roles. |
| `DGATE_EXPLORE_WARN_THRESHOLD` | integer count | `5` | Number of counted direct exploration actions in a 10-minute window before a warning repeats. Parsed values are clamped to `2..50`; invalid values use `5`. |
| `DGATE_EXPLORE_STREAK_DIR` | directory path | `~/.local/state/dgate/explore-streak` | Overrides the per-session streak-state directory. Useful for tests or isolating state; normally do not set it. |

### Footprint scanning

| Variable | Type | Default when unset | Exact behavior |
|---|---|---|---|
| `DGATE_FOOTPRINT_INCLUDE_LIBRARY` | boolean-like string | unset/off | On macOS, `1`, `true`, or `yes` (case-insensitive) opts into scanning large `~/Library` application trees. The default excludes noisy system/application caches to avoid very slow scans. |

## 5. Web serve and auto-wake

| Variable | Type | Default when unset | Exact behavior |
|---|---|---|---|
| `DGATE_CF_ACCESS_TEAM` | Cloudflare team name/domain component | unset | Supplies the Cloudflare Access team when `--cf-access-team` is absent. Required together with an audience value to enable JWT validation. |
| `DGATE_CF_ACCESS_AUD` | Cloudflare Access audience tag | unset | Supplies the accepted JWT audience when `--cf-access-aud` is absent. The CLI flag wins over this variable. |
| `DGATE_CF_ACCESS_EMAIL` | email allowlist entry | unset | Restricts accepted Cloudflare Access identities when `--cf-access-email` is absent. Keep real addresses out of committed documentation and issue reports. |
| `DGATE_WAKE_STATE_FILE` | filesystem path | XDG/home auto-wake state path | Overrides the auto-wake persistence file when `--auto-wake-state` is absent. The default is `$XDG_STATE_HOME/dgate/lead-wake.json` if `XDG_STATE_HOME` is set, otherwise `~/.local/state/dgate/lead-wake.json`. |
| `DG_REPO` | repository path | unset | Repository fallback used by commands such as `dg todo-location` when `--repo` is absent. It does not replace explicit `--repo` flags. |

Cloudflare Access validation is fail-closed for external/proxy requests when enabled. Direct loopback requests remain local-only bypass traffic; proxy-forwarded requests need a valid RS256 JWT, issuer, audience, expiry/not-before window, and optional email match.

## 6. Worker CLIs, models, and tooling

### Worker binary resolution

For a roster-configured worker, the executable is resolved in this order:

1. Role spec `bin` in `roster.json`
2. CLI-specific environment variable
3. `PATH` lookup
4. Conventional fallback location when present (`~/.bun/bin/pi` for pi, `~/.local/bin/agy` for agy), otherwise the portable command name

| Variable | Applies to | Precedence note | Meaning |
|---|---|---|---|
| `PI_BIN` | pi workers | Checked before `HERDR_PI_BIN` | Absolute or command-name override for the pi executable. |
| `HERDR_PI_BIN` | pi workers | Checked after `PI_BIN` | Legacy/compat override for the pi executable. Prefer `PI_BIN` for new configuration. |
| `DEVIN_BIN` | Devin workers | only Devin-specific override | Absolute or command-name override for the Devin CLI. |
| `AGY_BIN` | agy workers | only agy-specific override | Absolute or command-name override for the agy CLI. |
| `CLAUDE_BIN` | Claude workers | only Claude-specific override | Absolute or command-name override for the Claude CLI. |
| `CODEX_BIN` | Codex workers | only Codex-specific override | Absolute or command-name override for the Codex CLI. |

### hc/herdr integration

| Variable | Type | Default when unset | Exact behavior |
|---|---|---|---|
| `HC_BIN` | executable path/name | `hc` | Overrides the hc executable for `dg send`, `dg reap`, and the pipeline runner. It is **not** honored by `dgate-gui`, which invokes literal `hc`; the web server's lead bridge also uses the literal `hc` integration path in v2. Put `hc` on `PATH` for those surfaces. |
| `HC_TERMINAL_ID` | terminal/session identifier | unset | Identifies the current hc terminal. Used as a fallback owner for scoped `dg reap`, as a parent notification target for pipeline escalation, as a session key fallback for explore warnings, and by `dg serve` to locate the operator console mailbox. |
| `HERDR_BIN` | executable path/name | `herdr` | Overrides the herdr executable used by live synchronization when it probes `herdr agent list --json`. Failure is non-fatal; missing herdr simply removes that optional worker source. |

### Model selection variables

| Variable | Type | Default when unset | Exact behavior |
|---|---|---|---|
| `HERDR_CODER_MODEL` | model name | roster/pipeline default | Fallback coder model for `dg pipeline init` and verifier/coder model propagation in `dg backprop` when `--coder-model` is absent. `--coder-model` wins. |
| `HERDR_VERIFIER_MODEL` | model name | roster/pipeline default | Fallback verifier model for `dg pipeline init` when `--verifier-model` is absent. The flag wins. |
| `HERDR_EXPLORE_MODEL` | model name | roster explore slot default | Fallback explore model for `dg pipeline init` when `--explore-model` is absent. The flag wins. |
| `HERDR_MODEL` | model name | unset | Fallback caller/lead model in `dg backprop` when `--caller-model` is absent. Used for same-model-family verification checks, not for selecting a worker executable. |

### Worker-local state directories

| Variable | Type | Default when unset | Exact behavior |
|---|---|---|---|
| `PI_CODING_AGENT_DIR` | directory path | pi's own default | When set, pi usage collection reads `<dir>/sessions`; when unset, token collection uses the conventional pi agent session root. Pipeline verifier launches intentionally inject an isolated verifier directory (defaulting to the user's `.pi/agent-verify` location) so session-dependent pi extensions do not interfere with `--no-session` verification workers. |
| `CODEX_HOME` | directory path | Codex default | When set, Codex usage collection reads `<dir>/sessions`; when unset, it uses the conventional Codex session root. |

## 7. Installer and collector integration variables

These variables are live but are not general `dg` runtime configuration.

| Variable | Type | Default when unset | Exact behavior |
|---|---|---|---|
| `DGATE_BIN_DIR` | directory path | `~/.local/bin` | Installer-only override used by `scripts/install-global.ts` when `--bin-dir` is absent. It controls where wrapper scripts are written; it does not affect runtime database or roster resolution. |
| `DG_COLLECT_BIN` | executable path/name | collector default | Used by the pi collector extension integration to locate the collection binary. It is not read by the core `dg` command dispatcher. |

## 8. Deprecated and legacy aliases

| Legacy variable | Current replacement | Status | Migration guidance |
|---|---|---|---|
| `DECISION_ORCHESTRATOR_DB_PATH` | `DGATE_DB_PATH` | accepted legacy alias | Set only `DGATE_DB_PATH`; remove the old name after confirming no older scripts depend on it. |
| `GEMINI_TRICK_DB_PATH` | `DGATE_DB_PATH` | accepted legacy alias | Set only `DGATE_DB_PATH`; this name survives only for database-path compatibility. |
| `DGATE_ORCHESTRATOR_ROOT` | normally no replacement needed | legacy compatibility override | Used by dispatch to locate fallback `.herdr/roles/<role>.md` contracts when the target repository does not contain them. It reflects the old product name. Prefer copying role contracts into the target repository or running from the dgate repository layout rather than depending on this override. |

`HERDR_*` is also a historical prefix, but it is not deprecated as a group: role, roster, model, write, and delegation variables in this catalog are active v2 contracts.

## 9. Safety and scripting guidance

1. **Do not export secrets globally.** Use a local shell or a `chmod 600` environment file loaded only when needed. Never place `GEMINI_DECISION_API_KEY` in repository files.
2. **Prefer flags in scripts.** Environment variables are process-global and easy to leak into child workers. Flags make invocation-local intent visible.
3. **Treat hook variables as policy inputs, not proof of enforcement.** Verify `.agents/hooks.json` exists and the agent runtime actually invokes `dg hook --guard`/`--collect`.
4. **Do not parse paths out of human output.** Use `--json` (or `--json=1`) where supported and inspect explicit JSON fields.
5. **Remember the GUI/TUI exception.** Dashboard binaries are configured by flags, not by the environment catalog above.
