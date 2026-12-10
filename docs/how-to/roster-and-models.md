[Docs Hub](../README.md) · [Workflow](../WORKFLOW.md) · [Roster Example](../../.herdr/roster.example.json)

# How to Configure Rosters and Model Families

A roster tells `dgate` which CLI, binary, provider, model, and permission posture each role should use. It is the control point for heterogeneous orchestration: coders, verifiers, explorers, advisors, leads, and subleads do not need to come from the same model family.

Use this guide when you want to:

- pin a specific coder/verifier pair;
- run without a particular CLI;
- separate cheap exploration from expensive coding;
- enforce per-day turn budgets;
- attach cost data to routing and reports.

## 1. Roster discovery precedence

Roster resolution is deterministic. The first existing source wins:

1. `--roster <path>`
2. `HERDR_ROSTER_PATH`
3. `<repo>/.herdr/roster.json`
4. `~/.config/herdr-quad/roster.json`

Examples:

```bash
# Highest precedence: explicit flag
dg route --task-kind multi_edit --risk medium --title "example" \
  --roster /path/to/repo/.herdr/roster.json --json

# Second precedence: environment variable
export HERDR_ROSTER_PATH=/path/to/repo/.herdr/roster.json

# Third precedence: repo-local roster
#   /path/to/repo/.herdr/roster.json

# Fourth precedence: global roster
#   ~/.config/herdr-quad/roster.json
```

Use repo-local rosters for project-specific trust boundaries. Use the global roster for personal defaults. Use `--roster` in tests and tutorials because it is explicit.

## 2. Profile schema walkthrough

The roster is profile-oriented. A profile groups role assignments under one name; `defaultProfile` selects the normal profile and `fallbackProfile` selects the safer or cheaper profile to use when the primary path is unavailable or undesirable.

A complete structural skeleton looks like this:

```json
{
  "defaultProfile": "zero-agy",
  "fallbackProfile": "zero-agy",
  "dailyTurnBudgets": {
    "devin": 200,
    "pi": 400,
    "claude": 0,
    "codex": 0,
    "agy": 0
  },
  "profiles": {
    "zero-agy": {
      "lead": {
        "cli": "devin",
        "bin": "devin",
        "provider": "devin",
        "model": "<lead-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "devin",
        "pricing": {
          "inputUsdPerMillion": 0,
          "outputUsdPerMillion": 0,
          "cacheReadUsdPerMillion": 0,
          "cacheWriteUsdPerMillion": 0
        }
      },
      "coder": {
        "cli": "devin",
        "bin": "devin",
        "provider": "devin",
        "model": "<coder-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "devin"
      },
      "verifier": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<verifier-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi"
      }
    }
  }
}
```

Field meanings:

| Field | Meaning | Practical guidance |
|---|---|---|
| `cli` | logical CLI adapter name | use the worker family the role will invoke |
| `bin` | executable name or path | prefer a stable binary name on `PATH`; absolute user-specific paths are not portable |
| `provider` | model/provider family | used for capability, cost, and heterogeneous separation reasoning |
| `model` | exact model identifier for that CLI/provider | keep this explicit; do not rely on hidden defaults for critical roles |
| `thinking` | reasoning effort/depth label understood by the adapter | use lower effort for cheap exploration and higher effort for risky implementation |
| `readonly` | whether the role is expected not to write | verifiers and advisors should normally be `true` |
| `onDemand` | whether the role may be launched only when needed | usually `true` for episodic verifier/advisor work |
| `permissionMode` | CLI permission posture | use the least powerful mode that can complete the role |
| `quotaBucket` | budget/accounting bucket | group roles that consume the same upstream quota |
| `pricing` | optional per-role pricing override | prefer the central pricing file when many roles share a model |

The recipes below are valid JSON skeletons. Replace `<...>` placeholders with the model identifiers approved in your environment. Do not invent private endpoint names or paste API keys into the roster; roster files are configuration, not secret storage.

## 3. Dynamic `θ_sharp` behavior

`dgate` routing compares the expected value of a sharp/solo route against split/delegate routes. When `--roster` or `--profile` is provided, that comparison is not purely static: roster capability, cost, role availability, and model assignment can move the effective `θ_sharp` threshold.

Operational consequence:

- a roster with a strong cheap coder can make sharp execution more attractive;
- a roster with expensive or unavailable coders can make splitting/verification more attractive;
- the same task can route differently under two profiles even when every other flag is identical.

Always compare route output with the exact roster you intend to use:

```bash
dg route \
  --task-kind multi_edit \
  --risk medium \
  --title "compare roster-sensitive routing" \
  --roster /path/to/repo/.herdr/roster.json \
  --profile zero-agy \
  --json
```

## 4. Heterogeneous coder/verifier separation rule

Use different model families for implementation and verification whenever possible.

| Coder family | Acceptable verifier families | Avoid |
|---|---|---|
| Devin | pi, Codex, Claude, agy | Devin verifying its own work |
| Claude | Codex, pi, Devin, agy | Claude verifying Claude |
| Codex | Claude, pi, Devin, agy | Codex verifying Codex |
| agy | Devin, pi, Claude, Codex | agy verifying agy |

This is not cosmetic. A verifier from the same family is more likely to share blind spots, repeat the same misreading, or accept the same unsupported assumption.

## 5. Recipe 1 — `zero-agy`

Use when `agy` is unavailable or intentionally disabled. Devin implements; pi verifies.

```json
{
  "defaultProfile": "zero-agy",
  "fallbackProfile": "zero-agy",
  "dailyTurnBudgets": {
    "devin": 200,
    "pi": 400,
    "agy": 0
  },
  "profiles": {
    "zero-agy": {
      "lead": {
        "cli": "devin",
        "bin": "devin",
        "provider": "devin",
        "model": "<lead-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "devin"
      },
      "explore": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<explore-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi"
      },
      "coder": {
        "cli": "devin",
        "bin": "devin",
        "provider": "devin",
        "model": "<coder-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "devin"
      },
      "verifier": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<verifier-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi"
      },
      "advisor": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<advisor-model>",
        "thinking": "high",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi"
      }
    }
  }
}
```

## 6. Recipe 2 — `custom-agy-devin`

Use when `agy` is the preferred implementation CLI but verification should remain outside the agy family.

```json
{
  "defaultProfile": "custom-agy-devin",
  "fallbackProfile": "zero-agy",
  "dailyTurnBudgets": {
    "agy": 200,
    "devin": 120,
    "pi": 300
  },
  "profiles": {
    "custom-agy-devin": {
      "lead": {
        "cli": "devin",
        "bin": "devin",
        "provider": "devin",
        "model": "<lead-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "devin"
      },
      "explore": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<explore-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi"
      },
      "coder": {
        "cli": "agy",
        "bin": "agy",
        "provider": "agy",
        "model": "<agy-coder-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "agy"
      },
      "verifier": {
        "cli": "devin",
        "bin": "devin",
        "provider": "devin",
        "model": "<devin-verifier-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "devin"
      }
    },
    "zero-agy": {
      "coder": {
        "cli": "devin",
        "bin": "devin",
        "provider": "devin",
        "model": "<coder-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "devin"
      },
      "verifier": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<verifier-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi"
      }
    }
  }
}
```

## 7. Recipe 3 — `claude-hybrid`

Use when Claude is the preferred coder but verification must come from a different family.

```json
{
  "defaultProfile": "claude-hybrid",
  "fallbackProfile": "claude-hybrid",
  "dailyTurnBudgets": {
    "claude": 200,
    "codex": 160,
    "pi": 300
  },
  "profiles": {
    "claude-hybrid": {
      "lead": {
        "cli": "claude",
        "bin": "claude",
        "provider": "claude",
        "model": "<claude-lead-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "claude"
      },
      "explore": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<explore-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi"
      },
      "coder": {
        "cli": "claude",
        "bin": "claude",
        "provider": "claude",
        "model": "<claude-coder-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "claude"
      },
      "verifier": {
        "cli": "codex",
        "bin": "codex",
        "provider": "codex",
        "model": "<codex-verifier-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "codex"
      },
      "advisor": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<advisor-model>",
        "thinking": "high",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi"
      }
    }
  }
}
```

## 8. Recipe 4 — `codex-only`

This recipe means “Codex is the only paid coding CLI in use,” not “use the same model family for verification.” The verifier deliberately remains outside Codex. If you do not have `pi`, replace it with another non-Codex verifier family available in your environment.

```json
{
  "defaultProfile": "codex-only",
  "fallbackProfile": "codex-only",
  "dailyTurnBudgets": {
    "codex": 240,
    "pi": 300,
    "claude": 0,
    "devin": 0,
    "agy": 0
  },
  "profiles": {
    "codex-only": {
      "lead": {
        "cli": "codex",
        "bin": "codex",
        "provider": "codex",
        "model": "<codex-lead-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "codex"
      },
      "explore": {
        "cli": "codex",
        "bin": "codex",
        "provider": "codex",
        "model": "<codex-explore-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "codex"
      },
      "coder": {
        "cli": "codex",
        "bin": "codex",
        "provider": "codex",
        "model": "<codex-coder-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "codex"
      },
      "verifier": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<pi-verifier-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi"
      }
    }
  }
}
```

## 9. Recipe 5 — `devin+pi-verifier`

Use when Devin is the primary implementation surface and pi is the independent verification surface.

```json
{
  "defaultProfile": "devin-pi-verifier",
  "fallbackProfile": "devin-pi-verifier",
  "dailyTurnBudgets": {
    "devin": 240,
    "pi": 400
  },
  "profiles": {
    "devin-pi-verifier": {
      "lead": {
        "cli": "devin",
        "bin": "devin",
        "provider": "devin",
        "model": "<devin-lead-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "devin"
      },
      "explore": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<pi-explore-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi"
      },
      "coder": {
        "cli": "devin",
        "bin": "devin",
        "provider": "devin",
        "model": "<devin-coder-model>",
        "thinking": "high",
        "readonly": false,
        "onDemand": true,
        "permissionMode": "dangerous",
        "quotaBucket": "devin"
      },
      "verifier": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<pi-verifier-model>",
        "thinking": "medium",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi",
        "pricing": {
          "inputUsdPerMillion": 0,
          "outputUsdPerMillion": 0,
          "cacheReadUsdPerMillion": 0,
          "cacheWriteUsdPerMillion": 0
        }
      },
      "advisor": {
        "cli": "pi",
        "bin": "pi",
        "provider": "pi",
        "model": "<pi-advisor-model>",
        "thinking": "high",
        "readonly": true,
        "onDemand": true,
        "permissionMode": "readonly",
        "quotaBucket": "pi"
      }
    }
  }
}
```

## 10. Validate a roster before use

Run the read-only environment check:

```bash
dg setup --check --json
```

Then compare a deterministic route under the explicit profile:

```bash
DECISION_API=off dg route \
  --task-kind multi_edit \
  --risk medium \
  --title "validate roster" \
  --roster /path/to/repo/.herdr/roster.json \
  --profile devin-pi-verifier \
  --json
```

Validation checklist:

- JSON parses;
- the selected profile exists;
- every referenced binary is actually installed or intentionally optional;
- verifier family differs from coder family;
- read-only roles are marked read-only;
- quota buckets match real upstream accounts;
- no secrets or personal local paths were written into the roster.

## 11. Cost configuration

The central pricing file is:

```text
~/.config/herdr-quad/pricing.json
```

Override it with:

```bash
export DGATE_PRICING_FILE=/path/to/pricing.json
```

Start from [pricing.sample.json](../pricing.sample.json), then measure real usage:

```bash
dg stats --cost --timing --days 7
```

Generate a reviewable report:

```bash
dg report --days 7 --out /tmp/dgate-cost-report.md
```

Cost hygiene:

- keep provider/model keys aligned with roster `provider` and `model` values;
- include cache-read/cache-write prices when your provider exposes them;
- treat zero prices as “unknown/free for this exercise,” not proof that usage is actually free;
- do not put API keys in pricing files.

## 12. Limits configuration

Repo-specific operational limits live in:

```text
.herdr/limits.json
```

Start from [limits.sample.json](../limits.sample.json).

The worktree cap can also be influenced by:

```bash
export DGATE_MAX_WORKTREES=4
```

Use limits as hard operational boundaries, not aspirations. If a plan requires more parallel worktrees than the cap, split the plan into waves.

## 13. Common failure modes

| Symptom | Cause | Fix |
|---|---|---|
| route does not change after editing global roster | a repo roster or explicit `--roster` has higher precedence | print/inspect the effective path you intend; use explicit `--roster` in tests |
| verifier repeats coder mistake | same model family used for both roles | change verifier to a heterogeneous family |
| verifier edits files | `readonly` not set or permission mode too broad | set `readonly: true` and a read-only permission posture |
| cost report is zero or misleading | missing/incomplete pricing table | update `pricing.json` from the sample and rerun stats |
| worker quota exhausted too early | shared quota bucket not represented | group roles under the correct `quotaBucket` and lower `dailyTurnBudgets` |
| profile works locally but not in repo automation | automation uses repo-local roster instead of global roster | copy intentional settings into `<repo>/.herdr/roster.json` or pass `--roster` |

Next: [Pipeline and merge train](./pipeline-and-merge-train.md) for deterministic lifecycle automation, or [Security and guard hooks](./security-and-guard-hooks.md) for enforcement boundaries.
