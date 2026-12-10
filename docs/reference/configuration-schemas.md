# Configuration Schemas Reference

[← Docs Hub](../README.md) · [CLI Reference](./cli-reference.md) · [Environment Variables](./environment-variables.md) · [Exit Codes](./exit-codes.md) · [Troubleshooting](./troubleshooting.md)

This reference collects the file formats that connect dgate to rosters, pricing, limits, verdicts, editor/agent hooks, TODO location state, and pipeline state.

**How to read these schemas:**

- Fields marked **operator-owned** may be edited deliberately.
- Fields marked **engine-owned** are written by `dg` and should normally be inspected, not edited.
- JSON examples use placeholders and comments for explanation. Strip comments before using an example as strict JSON.
- Do not put secrets, personal absolute paths, private network addresses, or real email addresses in committed copies.

Related samples and templates:

- [roster example](../../.herdr/roster.example.json)
- [pricing sample](../pricing.sample.json)
- [limits sample](../limits.sample.json)
- [verifier brief template](../verifier-brief-template.md)

## 1. `roster.json`

**Locations:**

1. explicit `--roster` path where supported
2. `HERDR_ROSTER_PATH`
3. `~/.config/herdr-quad/roster.json`
4. repository-local `.herdr/roster.json` when used by the workflow

**Purpose:** declares the worker pool, CLI/model assignments, role eligibility, and optional routing parameters used by `route`, `dispatch`, `explore`, `setup`, and pipeline defaults.

### Annotated shape

```jsonc
{
  "version": 1,
  "theta_sharp": 0.70,              // optional roster-derived sharp threshold; default policy value is 0.70
  "workers": [
    {
      "name": "coder-main",          // stable display/selection name
      "cli": "pi",                   // worker CLI family; use values understood by dispatch/explore
      "model": "model-placeholder",  // no secrets; model selection only
      "roles": ["coder"],            // canonical roles: lead, sublead, explore, coder, verifier, advisor
      "bin": "pi",                   // optional executable override; prefer env vars for machine-local paths
      "enabled": true
    },
    {
      "name": "verifier-independent",
      "cli": "codex",
      "model": "other-model-family-placeholder",
      "roles": ["verifier"],
      "enabled": true
    }
  ],
  "profiles": {
    "default": {
      "coder": "coder-main",
      "verifier": "verifier-independent",
      "explore": "explore-placeholder"
    }
  }
}
```

### Field table

| Field | Owner | Type | Meaning | Validation/operational notes |
|---|---|---|---|---|
| `version` | operator | integer | Roster format version. | Keep stable unless migrating the whole file. |
| `theta_sharp` | operator | number | Optional sharp-routing threshold. | Default policy is `0.70` when not roster-derived. Higher values make sharp routing more selective. |
| `workers` | operator | array | Worker entries available for routing/dispatch. | Entries should have stable names and canonical roles. |
| `workers[].name` | operator | string | Human- and automation-facing worker key. | Must be unique in practice. |
| `workers[].cli` | operator | string | Worker CLI family. | Must correspond to an installed/detectable CLI for execution. |
| `workers[].model` | operator | string | Worker model selection. | Verification independence compares model families; do not use the same family for producer and verifier when independent verification is required. |
| `workers[].roles` | operator | array of strings | Role eligibility. | Canonical role spellings are `lead`, `sublead`, `explore`, `coder`, `verifier`, `advisor`. |
| `workers[].bin` | operator | string | Optional executable override. | Machine-local absolute paths should stay out of committed samples. Environment variables such as `PI_BIN`, `DEVIN_BIN`, `AGY_BIN`, `CLAUDE_BIN`, and `CODEX_BIN` are usually cleaner. |
| `workers[].enabled` | operator | boolean | Whether the worker can be selected. | Disabled workers should not be assigned new work. |
| `profiles` | operator | object | Named role-to-worker mappings. | `route`/`explore` expose profile selection flags. |

### Setup interaction

`dg setup --yes` preserves a valid existing roster. Use `dg setup --yes --force` only when intentionally overwriting it. Setup reports roster and secrets presence without exposing secret values.

## 2. `pricing.json`

**Default location:** `~/.config/herdr-quad/pricing.json`

**Override:** `DGATE_PRICING_FILE`

**Purpose:** supplies per-model token prices used by usage/cost accounting in `dg stats`, records, and reports.

### Annotated shape

```jsonc
{
  "version": 1,
  "currency": "USD",
  "models": {
    "model-placeholder": {
      "input_per_million": 0.0,
      "output_per_million": 0.0,
      "cache_read_per_million": 0.0,
      "cache_write_per_million": 0.0
    }
  }
}
```

### Field table

| Field | Owner | Type | Meaning | Notes |
|---|---|---|---|---|
| `version` | operator | integer | Pricing-file format version. | Keep aligned with the sample. |
| `currency` | operator | string | Display currency. | Current reporting is cost-oriented; keep `USD` unless the deployment explicitly supports another unit. |
| `models` | operator | object | Map of model names to price entries. | Model keys must match the names present in usage records for accurate attribution. |
| `input_per_million` | operator | number | Cost per one million input tokens. | Use public list prices or internal accounting rates. |
| `output_per_million` | operator | number | Cost per one million output tokens. | Usually higher than input cost. |
| `cache_read_per_million` | operator | number | Cost per one million cache-read tokens. | Set when the provider exposes cache pricing. |
| `cache_write_per_million` | operator | number | Cost per one million cache-write tokens. | Set when the provider exposes cache pricing. |

`dg record` can carry `--input-tokens`, `--output-tokens`, `--cache-read-tokens`, `--cache-write-tokens`, `--cost-usd`, and `--cost-status`. Pricing data is accounting input, not a safety gate.

## 3. `limits.json`

**Location:** `.herdr/limits.json` in the repository

**Purpose:** repository-local safety and concurrency limits consumed by guard/dispatch logic.

### Annotated shape

```jsonc
{
  "version": 1,
  "max_worktrees": 5,
  "max_subleads": 2,
  "explore_warn_threshold": 3,
  "require_verdict": true,
  "merge_gate": true
}
```

### Field table

| Field | Owner | Type | Meaning | Notes |
|---|---|---|---|---|
| `version` | operator | integer | Limits format version. | Keep aligned with the repository sample. |
| `max_worktrees` | operator | integer | Maximum active coding worktrees. | `DGATE_MAX_WORKTREES` is the environment-level override/input; strict dispatch fails closed at the cap. |
| `max_subleads` | operator | integer | Maximum active subleads. | `DGATE_MAX_SUBLEADS` is the related environment input. |
| `explore_warn_threshold` | operator | integer | Soft warning threshold for repeated lead exploration. | Warning state is a hint, not a substitute for write guards. |
| `require_verdict` | operator | boolean | Whether protected completion requires verdict evidence. | Keep enabled for risky write workflows. |
| `merge_gate` | operator | boolean | Whether merge actions are gated. | Complements `HERDR_MERGE_GATE`. |

Treat limits as policy. Do not loosen them merely to make a failing dispatch pass; diagnose the underlying blockage using [Troubleshooting](./troubleshooting.md).

## 4. Verdict JSON

**Path convention:** `.herdr/verify/<fork_id>-verdict.json`

**Purpose:** independent verifier output consumed by `dg backprop --verdict-file` and pipeline verification transitions. This file is safety evidence. It must be complete, machine-readable, and tied to the exact head being verified.

### Concrete shape

```json
{
  "verdict": "pass",
  "summary": "Independent verification completed against the expected head.",
  "head_sha": "0123456789abcdef0123456789abcdef01234567",
  "verifier_model": "verifier-model-placeholder",
  "producer_model": "producer-model-placeholder",
  "findings": [
    {
      "severity": "blocking",
      "title": "Short finding title",
      "detail": "Evidence and impact.",
      "file": "relative/path/example",
      "lines": "10-20"
    }
  ],
  "checks": [
    {
      "name": "targeted-test-or-review-check",
      "status": "pass",
      "command": "command-placeholder",
      "evidence": "short output summary or artifact path"
    }
  ]
}
```

### Field table

| Field | Required | Type | Meaning | Fail-closed rules |
|---|---|---|---|---|
| `verdict` | yes | string | Verification outcome, normally `pass`, `rework`, or `fail`. | `rework`/`fail` cause `dg backprop --verdict-file` to stop with exit 3. |
| `summary` | yes | string | Concise verifier summary. | Must describe the actual verification, not merely restate the prompt. |
| `head_sha` | yes | string | Commit SHA verified by the verifier. | Compared with `--expected-head`; drift causes exit 3. |
| `verifier_model` | yes | string | Model used by the verifier. | Same model family as producer is rejected for independent verification. |
| `producer_model` | yes | string | Model that produced the implementation. | Used for independence validation. |
| `findings` | yes | array | Structured findings. | Blocking findings are incompatible with a pass verdict. |
| `findings[].severity` | per finding | string | Severity such as blocking/major/minor/info. | Use consistent severity vocabulary in a repository. |
| `findings[].title` | per finding | string | Short finding label. | Should be actionable. |
| `findings[].detail` | per finding | string | Evidence and impact. | Do not include secrets. |
| `findings[].file` | optional | string | Repository-relative affected file. | Avoid dead or personal absolute paths. |
| `findings[].lines` | optional | string | Line or range reference. | Human-readable range; not a machine-critical field. |
| `checks` | yes | array | Verification commands/checks performed. | Missing or malformed check evidence can make the verdict unusable. |
| `checks[].name` | per check | string | Check name. | Use stable names for trend analysis. |
| `checks[].status` | per check | string | Result such as pass/fail/not-run. | Do not mark unexecuted checks as passed. |
| `checks[].command` | optional | string | Command or check identifier. | Redact secrets. |
| `checks[].evidence` | optional | string | Concise output summary or artifact reference. | Keep large logs outside the verdict when possible. |

A `pass` verdict is not fully closed until `dg backprop` records it; otherwise ownership can remain open. See [Troubleshooting](./troubleshooting.md#verification--backprop-exit-3).

## 5. `.agents/hooks.json`

**Purpose:** connects agent tool events to dgate's guard and collection surfaces:

- **PreToolUse** invokes the guard path (`dg hook --guard`)
- **PostToolUse** invokes the collection path (`dg hook --collect`)

The exact host-agent hook syntax is controlled by the agent runtime. The dgate contract is the command contract: hook payloads arrive on stdin as JSON, and `dg hook` is fail-open with process exit 0.

### Annotated integration shape

```jsonc
{
  "hooks": {
    "PreToolUse": [
      {
        "name": "dgate-guard",
        "command": "dg hook --guard",
        "stdin": "tool-event-json"
      }
    ],
    "PostToolUse": [
      {
        "name": "dgate-collect",
        "command": "dg hook --collect",
        "stdin": "tool-event-json"
      }
    ]
  }
}
```

### Operational contract

| Hook | Direction | Payload | Output expectation | Failure posture |
|---|---|---|---|---|
| PreToolUse guard | agent runtime → `dg hook --guard` | JSON describing the proposed tool event | JSON decision/hint consumed by the runtime | Fail-open `{}` and exit 0 so a broken guard path does not silently corrupt tool control flow. |
| PostToolUse collect | agent runtime → `dg hook --collect` | JSON describing the completed tool event | collection acknowledgement or empty JSON | Fail-open `{}` and exit 0; telemetry loss must not masquerade as a tool failure. |

Because hooks fail open, hook exit 0 is not proof that a write was recorded. Use `dg stats --json` or database-backed reports when auditing collection health.

## 6. `.herdr/todo-path`

**Purpose:** records the repository-specific TODO Flow location selected through `dg todo-location`.

**Management rule:** treat this as engine-owned state. Use commands rather than manual edits:

```sh
dg todo-location show --repo /path/to/repo
dg todo-location '<spec>' --repo /path/to/repo
dg todo-location clear --repo /path/to/repo
```

`--repo` wins over `DG_REPO`. Invalid specifications are rejected by the command validator with exit 2. If clearing the file fails, the operation may pass through the non-`wrap` fatal fallback path described in [Exit Codes](./exit-codes.md), so inspect stderr rather than relying on status alone.

## 7. Pipeline state JSON

**Path convention:** `.herdr/pipeline/<fork_id>.json`

**Purpose:** engine-owned state machine for `dg pipeline init`, `step`, `status`, and `run`. It connects a fork, brief, branch, optional explore phase, implementation, independent verification, rework/escalation, and merge handoff.

### Annotated shape

```jsonc
{
  "version": 1,
  "fork_id": "fork-placeholder",
  "brief": "relative/brief/path.md",
  "branch": "feature/branch-placeholder",
  "worktree": "optional-worktree-placeholder",
  "scope": "optional-scope-placeholder",
  "phase": "engine-owned-phase",
  "max_reworks": 2,
  "models": {
    "coder": "coder-model-placeholder",
    "verifier": "verifier-model-placeholder",
    "explore": "explore-model-placeholder"
  },
  "explore": {
    "skip": false,
    "with": true
  },
  "head": "0123456789abcdef0123456789abcdef01234567",
  "pr": null,
  "reworks": 0,
  "transitions": [
    {
      "event": "engine-event-placeholder",
      "at": "timestamp-placeholder",
      "reason": "optional-reason",
      "context_map": "optional-context-map"
    }
  ]
}
```

### Lifecycle and transitions

At operator level, the lifecycle is:

```text
initialized
  → optional exploration
  → implementation/coding
  → independent verification
  → pass-to-merge handoff
    or rework
    or escalation after repeated/blocked failure
```

`dg pipeline step` records transition inputs such as `--event`, `--head`, `--verdict-file`, `--pr`, `--reason`, `--stalled`, and `--context-map`. `dg pipeline run` advances the state machine up to `--max-steps` (default 20). Verification escalation is fail-closed and can exit 3.

### Field table

| Field | Owner | Type | Meaning |
|---|---|---|---|
| `version` | engine | integer | State format version. |
| `fork_id` | engine | string | Owning fork identifier; comes from required `pipeline init --fork`. |
| `brief` | engine | string | Brief path supplied at initialization. |
| `branch` | engine | string | Branch supplied at initialization. |
| `worktree` | engine | string/null | Optional isolated worktree path. |
| `scope` | engine | string/null | Optional scope constraint. |
| `phase` | engine | string | Current engine-owned phase. Do not hand-edit. |
| `max_reworks` | engine | integer | Rework budget supplied at initialization. |
| `models` | engine | object | Model selections for coder/verifier/explore. |
| `explore.skip` / `explore.with` | engine | boolean | Whether exploration was skipped or explicitly enabled. The CLI flags have the trailing-boolean parser quirk documented in troubleshooting. |
| `head` | engine | string/null | Current head associated with verification/transition state. |
| `pr` | engine | string/integer/null | Pull-request identity after merge handoff exists. |
| `reworks` | engine | integer | Count of rework cycles consumed. |
| `transitions` | engine | array | Append-only audit trail of accepted step events. |

**Safety rule:** do not repair a pipeline by editing this JSON unless a maintainer has explicitly chosen state surgery as the recovery plan. Prefer `status`, valid `step` events, `run --dry-run`, or recreating the fork state.

## Validation checklist

Before committing configuration changes:

1. Validate strict JSON with the repository's normal tooling or a local JSON parser.
2. Confirm no secrets, real email addresses, personal absolute paths, or private network addresses are present.
3. Confirm producer and verifier models are not in the same family for independently verified work.
4. Keep sample files placeholder-only.
5. Run `dg setup --check --json` and inspect the JSON rather than relying only on process exit status.
