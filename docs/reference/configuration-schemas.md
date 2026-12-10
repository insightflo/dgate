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
3. `<repo>/.herdr/roster.json`
4. `~/.config/herdr-quad/roster.json`

**Purpose:** declares profile-based role bindings for the five canonical runtime slots (`lead`, `explore`, `coder`, `verifier`, `advisor`), per-profile turn budgets, optional fallback profiles, and optional relative-cost routing weights used by `route`, `dispatch`, `explore`, `setup`, and pipeline defaults.

### Annotated shape

```json
{
  "defaultProfile": "agy-quad",
  "profiles": {
    "agy-quad": {
      "description": "Higher-capability agy lead/verifier/advisor profile with a quota-saver fallback.",
      "fallbackProfile": "quota-saver",
      "dailyTurnBudgets": { "agy": 20, "pi": 120, "devin": 80 },
      "roles": {
        "lead": { "cli": "agy", "model": "<agy-lead-model>", "permissionMode": "auto", "pricing": { "relativeCost": 5.0 } },
        "explore": { "cli": "pi", "model": "<pi-explore-model>", "thinking": "medium", "readonly": true, "pricing": { "relativeCost": 1.0 } },
        "coder": { "cli": "devin", "permissionMode": "auto", "pricing": { "relativeCost": 3.0 } },
        "verifier": { "cli": "agy", "model": "<agy-verifier-model>", "readonly": true, "pricing": { "relativeCost": 1.5 } },
        "advisor": { "cli": "agy", "model": "<agy-advisor-model>", "readonly": true, "onDemand": true, "quotaBucket": "agy", "pricing": { "relativeCost": 8.0 } }
      }
    },
    "quota-saver": {
      "description": "Lower-cost fallback profile with zero agy use.",
      "dailyTurnBudgets": { "agy": 0, "pi": 200, "devin": 80 },
      "roles": {
        "lead": { "cli": "pi", "model": "<pi-lead-model>", "thinking": "max", "pricing": { "relativeCost": 5.0 } },
        "explore": { "cli": "pi", "model": "<pi-explore-model>", "thinking": "medium", "readonly": true, "pricing": { "relativeCost": 1.0 } },
        "coder": { "cli": "devin", "permissionMode": "auto", "pricing": { "relativeCost": 3.0 } },
        "verifier": { "cli": "pi", "model": "<pi-verifier-model>", "thinking": "max", "readonly": true, "pricing": { "relativeCost": 1.5 } },
        "advisor": { "cli": "pi", "model": "<pi-advisor-model>", "thinking": "high", "readonly": true, "onDemand": true, "quotaBucket": "pi", "pricing": { "relativeCost": 8.0 } }
      }
    }
  }
}
```

### Field table

| Field | Owner | Type | Meaning | Validation/operational notes |
|---|---|---|---|---|
| `defaultProfile` | operator | string | Profile selected when `--profile` is not supplied. | Must name a key under `profiles` for predictable behavior. |
| `profiles` | operator | object | Named profile map. | Partial profiles inherit built-in defaults where the loader supports inheritance. |
| `profiles.<name>.description` | operator | string | Human-readable profile summary. | Optional. |
| `profiles.<name>.dailyTurnBudgets` | operator | object | Per-CLI daily turn budgets for this profile. | Profile-level field; do not place it at the JSON root. Use `0` for intentionally disabled CLI families. |
| `profiles.<name>.fallbackProfile` | operator | string | Optional safer/cheaper fallback profile. | Profile-level field; reference another profile in the same file. |
| `profiles.<name>.roles` | operator | object | Canonical role-slot bindings. | Required for a profile to bind roles. Role objects directly under `profiles.<name>` are not the loader contract. |
| `profiles.<name>.roles.lead` | operator | object/null | Lead slot binding. | One of exactly five canonical slots. |
| `profiles.<name>.roles.explore` | operator | object/null | Read-only exploration slot binding. | Usually low-cost and `readonly: true`. |
| `profiles.<name>.roles.coder` | operator | object/null | Implementation slot binding. | Should differ in model family from `verifier` for independent verification. |
| `profiles.<name>.roles.verifier` | operator | object/null | Independent verification slot binding. | Should be read-only and outside the producer's model family. |
| `profiles.<name>.roles.advisor` | operator | object/null | On-demand advisor slot binding. | Usually read-only and `onDemand: true`. |
| `roles.<slot>.cli` | operator | string | Logical worker CLI adapter. | Must correspond to an installed/detectable CLI for execution. |
| `roles.<slot>.bin` | operator | string | Optional executable override. | Prefer stable command names or environment variables over machine-specific absolute paths. |
| `roles.<slot>.model` | operator | string | Model identifier. | Omit only when the CLI default is intentional. |
| `roles.<slot>.thinking` | operator | string | Reasoning-effort hint understood by the adapter. | Adapter-specific labels are not portable unless documented. |
| `roles.<slot>.readonly` | operator | boolean | Read-only role posture. | Keep `true` for explore/verifier/advisor roles. |
| `roles.<slot>.onDemand` | operator | boolean | Launch only when needed. | Useful for advisor/verifier quota control. |
| `roles.<slot>.permissionMode` | operator | string | CLI permission posture. | Use least privilege that can perform the role. |
| `roles.<slot>.quotaBucket` | operator | string | Shared upstream quota bucket. | Budgets are grouped by this accounting identity. |
| `roles.<slot>.pricing.relativeCost` | operator | number | Dimensionless relative cost weight for cost-aware routing. | This is not a dollar-per-token price; central token prices belong in `pricing.json`. |

Only the five canonical role slots are loaded. Additional keys inside `roles` (for example UI-specific aliases) are silently ignored rather than validated, so they can create a false sense of configuration. There is no top-level `workers` array or `theta_sharp` key in this schema; sharp-threshold inputs are derived from valid profile/role/cost data.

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

```json
{
  "maxWorktrees": 5,
  "writeRoots": ["."]
}
```

### Field table

| Field | Owner | Type | Meaning | Notes |
|---|---|---|---|---|
| `maxWorktrees` | operator | integer | Maximum active coding worktrees, excluding the main checkout. | Default is `5`. The snake_case alias `max_worktrees` is also accepted. `DGATE_MAX_WORKTREES` is the environment-level override/input. |
| `writeRoots` | operator | array of strings | Optional allowed relative write prefixes for shell-command write guards. | The snake_case alias `write_roots` is also accepted. Omit the key to disable write-root checking; use narrow roots for stricter repository policy. |

These are the only two keys parsed by the current loader. Do not add policy-looking keys such as version markers, verifier requirements, explore thresholds, or merge-gate booleans here; they will not enforce anything. Treat limits as policy. Do not loosen them merely to make a failing dispatch pass; diagnose the underlying blockage using [Troubleshooting](./troubleshooting.md).

## 4. Verdict JSON

**Path convention:** `.herdr/verify/<fork_id>-verdict.json`

**Purpose:** independent verifier output consumed by `dg backprop --verdict-file` and pipeline verification transitions. This file is safety evidence. It must be complete, machine-readable, and tied to the exact head being verified.

### Concrete shape

```json
{
  "schema_version": 1,
  "fork_id": "fk_replace_me",
  "decision": "pass",
  "reason": "Approved scope is implemented and the required verification evidence passes.",
  "findings": [],
  "merge_danger": {
    "door": "two-way",
    "blast_radius": "low — documentation-only example"
  },
  "producer_model": "producer-model-placeholder",
  "target_head": "0123456789abcdef0123456789abcdef01234567"
}
```

For a rework decision, `findings` carries machine-actionable evidence:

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
      "evidence": "The referenced check was not run and no passing output exists."
    }
  ],
  "merge_danger": {
    "door": "two-way",
    "blast_radius": "low — documentation-only example"
  },
  "producer_model": "producer-model-placeholder",
  "target_head": "0123456789abcdef0123456789abcdef01234567"
}
```

### Field table

| Field | Required | Type | Meaning | Fail-closed rules |
|---|---|---|---|---|
| `schema_version` | yes | integer | Verdict schema version. | Must be exactly `1`. |
| `fork_id` | yes | string | Fork being verified. | Must match the `--fork` passed to `dg backprop`. |
| `decision` | yes | string | Verification outcome. | Must be one of `pass`, `rework`, `fail`, or `human`. Non-pass outcomes stop protected automation; `human` parks for operator judgment. |
| `reason` | yes | string | Concise verifier rationale. | Must be non-empty and describe the actual verification decision. |
| `findings` | yes | array | Structured findings. | May be empty for a clean pass. Finding objects use the exact fields below. |
| `findings[].severity` | per finding | string | Finding severity. | Must be one of `P0`, `P1`, `P2`, or `info`. |
| `findings[].title` | per finding | string | Short finding label. | Should be actionable. |
| `findings[].evidence` | per finding | string | Reproducible evidence or impact summary. | Do not include secrets. |
| `merge_danger` | conditional (required in `strict` mode) | object | Merge-risk classification carried from the verified brief. | Optional in non-strict validation (`Option` in `verdict.rs`), required in `strict` dispatch mode (matches `docs/decision-gate-references.md`). |
| `merge_danger.door` | when `merge_danger` present | string | Change reversibility class. | Must be `one-way` or `two-way`. |
| `merge_danger.blast_radius` | when `merge_danger` present | string | Concise blast-radius description. | Keep factual and scope-specific. |
| `producer_model` | conditional (required for sublead backprop; recommended otherwise) | string | Model that produced the implementation. | Optional in standalone `verdict.rs`, enforced for sublead cross-model backprop to verify model-family separation. |
| `target_head` | yes | string | Full 40-character git commit SHA reviewed by the verifier. | Must match `--expected-head`; drift invalidates the verdict for protected automation. |

Do not add legacy outcome, summary, reviewed-head, issue-list, or check-list keys as substitutes for this contract. Evidence belongs in `reason` and `findings[].evidence`; large logs should remain outside the verdict and be referenced in operator-facing artifacts. A `pass` verdict is not fully closed until `dg backprop` records it; otherwise ownership can remain open. See [Troubleshooting](./troubleshooting.md#verification--backprop-exit-3).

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
dg todo-location --repo /path/to/repo
dg todo-location --repo /path/to/repo -- show
dg todo-location --repo /path/to/repo -- '<spec>'
dg todo-location --repo /path/to/repo -- clear
```

`--repo` wins over `DG_REPO`. The mode/spec token must follow `--` because the shared CLI parser routes post-`--` tokens to `args.rest`; a bare positional token before `--` is a usage error. Invalid specifications are rejected by the command validator with exit 2. If clearing the file fails, the operation may pass through the non-`wrap` fatal fallback path described in [Exit Codes](./exit-codes.md), so inspect stderr rather than relying on status alone.

## 7. Pipeline state JSON

**Path convention:** `.herdr/pipelines/<run_id>.json` (`run_id` defaults to `fork_id`, so in typical runs this is `.herdr/pipelines/<fork_id>.json`)

**Purpose:** engine-owned state machine for `dg pipeline init`, `step`, `status`, and `run`. It connects a fork, brief, branch, optional explore phase, implementation, independent verification, rework/escalation, and merge handoff.

### Annotated shape

Matches `PipelineState` serialized by `crates/dgate-core/src/pipeline.rs` and [Sublead Pipeline Design](../sublead-pipeline-design.md). Wall-clock timestamps are intentionally omitted (`시각 미포함`) to keep state transitions deterministic, and models are flat top-level fields (no nested `models` or `explore` objects):

```jsonc
{
  "schema_version": 1,
  "run_id": "fk_pipe1",
  "fork_id": "fk_pipe1",
  "brief_path": ".herdr/briefs/p1.md",
  "worktree_path": "/abs/wt",
  "branch": "feat/p1",
  "scope_glob": "docs/*",
  "phase": "verifier_running",
  "attempt": 0,
  "max_reworks": 2,
  "coder_model": "swe-2-1-max",
  "verifier_model": "deepseek-v4.1-flash",
  "explore_model": "deepseek-v4.1-flash",
  "context_map_path": ".herdr/context/fk_pipe1-map.md",
  "head_sha": "0123456789abcdef0123456789abcdef01234567",
  "last_verdict_path": ".herdr/verify/fk_pipe1-verdict.json",
  "history": [
    {
      "from": "init",
      "event": "init",
      "to": "coder_running",
      "action": "spawn_coder"
    }
  ]
}
```

Optional fields with `skip_serializing_if = Option::is_none` (`pr_number`, `escalation_reason`, `explore_model`, `context_map_path`, `note`, etc.) are omitted from the serialized JSON when unset.

### Lifecycle and transitions

At operator level, the lifecycle is:

```text
init
  → optional explore_running
  → coder_running
  → verifier_running
  → ready_pr (via g3-pass)
    or rework_pending
    or escalated after repeated/blocked failure
```

`dg pipeline step --fork <fork-id> --event <event>` records transition inputs (`--head`, `--verdict-file`, `--pr`, `--reason`, `--stalled`, `--context-map`). `dg pipeline run --fork <fork-id>` advances the state machine up to `--max-steps` (default 20). Verification escalation is fail-closed and exits `3`.

### Field table

| Field | Owner | Type | Meaning |
|---|---|---|---|
| `schema_version` | engine | integer | Must be `1`; loader rejects any other version. |
| `run_id` | engine | string | Run identifier (defaults to `fork_id` when unset). |
| `fork_id` | engine | string | Owning fork identifier; comes from required `pipeline init --fork`. |
| `brief_path` | engine | string | Brief path supplied at initialization (`--brief`). |
| `worktree_path` | engine | string/null | Optional isolated worktree path (`--worktree`). |
| `branch` | engine | string | Branch supplied at initialization (`--branch`). |
| `scope_glob` | engine | string/null | Optional scope glob constraint (`--scope`). |
| `phase` | engine | string | Current engine-owned phase (`init`, `explore_running`, `coder_running`, `verifier_running`, `rework_pending`, `advisor_g3_running`, `ready_pr`, `escalated`, `failed`). Do not hand-edit. |
| `attempt` | engine | integer | Rework/attempt counter consumed by the state machine. |
| `max_reworks` | engine | integer | Rework limit supplied at initialization (default `2`). |
| `coder_model` / `verifier_model` | engine | string | Flat model identifiers for coder and verifier stages. |
| `explore_model` | engine | string (optional) | Flat optional model identifier for the explore stage (omitted when unset). |
| `context_map_path` | engine | string (optional) | Path to the exploration context map produced during `explore_running`. |
| `head_sha` | engine | string (optional) | Latest commit SHA observed from coder completion. |
| `last_verdict_path` | engine | string (optional) | Path to the latest verifier verdict JSON passed via `--verdict-file`. |
| `pr_number` | engine | integer (optional) | Pull request number recorded on `g3-pass --pr` (omitted when unset). |
| `escalation_reason` | engine | string (optional) | Reason recorded when entering `escalated` phase (omitted when unset). |
| `history` | engine | array | Append-only deterministic transition entries (`from`, `event`, `to`, `action`, optional `note`; no timestamps). |

**Safety rule:** do not repair a pipeline by editing this JSON unless a maintainer has explicitly chosen state surgery as the recovery plan. Prefer `status`, valid `step` events, `run --dry-run`, or recreating the fork state.

## Validation checklist

Before committing configuration changes:

1. Validate strict JSON with the repository's normal tooling or a local JSON parser.
2. Confirm no secrets, real email addresses, personal absolute paths, or private network addresses are present.
3. Confirm producer and verifier models are not in the same family for independently verified work.
4. Keep sample files placeholder-only.
5. Run `dg setup --check --json` and inspect the JSON rather than relying only on process exit status.
