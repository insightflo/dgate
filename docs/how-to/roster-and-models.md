[Docs Hub](../README.md) · [Workflow](../WORKFLOW.md) · [Roster Example](../../.herdr/roster.example.json)

# How to Configure Rosters and Model Families

A roster tells `dgate` which CLI, binary, model, permission posture, and relative cost each canonical role slot should use. It is the control point for heterogeneous orchestration: explorers, coders, verifiers, advisors, and leads do not need to come from the same model family.

Use this guide when you want to:

- pin a specific coder/verifier pair;
- run without a particular CLI;
- separate cheap exploration from expensive coding;
- enforce per-day turn budgets;
- attach relative-cost data to routing and reports.

## 1. Roster discovery precedence

Roster resolution is deterministic. The first existing source wins:

1. `--roster <path>`
2. `HERDR_ROSTER_PATH`
3. `<repo>/.herdr/roster.json`
4. `~/.config/herdr-quad/roster.json`

Examples:

```bash
# Highest precedence: explicit flag
dg route --task-kind multi_edit --risk medium --title "example"   --roster /path/to/repo/.herdr/roster.json --json

# Second precedence: environment variable
export HERDR_ROSTER_PATH=/path/to/repo/.herdr/roster.json

# Third precedence: repo-local roster
#   /path/to/repo/.herdr/roster.json

# Fourth precedence: global roster
#   ~/.config/herdr-quad/roster.json
```

Use repo-local rosters for project-specific trust boundaries. Use the global roster for personal defaults. Use `--roster` in tests and tutorials because it is explicit.

## 2. Profile schema walkthrough

The roster is profile-oriented. `defaultProfile` selects the normal profile. Inside each profile, the loader reads exactly five canonical role slots nested under `roles`:

1. `lead`
2. `explore`
3. `coder`
4. `verifier`
5. `advisor`

`fallbackProfile` and `dailyTurnBudgets` are also **profile-level** fields: they belong at `profiles.<name>.fallbackProfile` and `profiles.<name>.dailyTurnBudgets`, not at the top level. Unknown role keys outside those five slots are silently ignored by the loader, so keep UI-specific or experimental overrides out of `roles` unless the runtime documents a canonical slot for them.

A complete structural skeleton looks like this:

```json
{
  "defaultProfile": "zero-agy",
  "profiles": {
    "zero-agy": {
      "description": "Zero-agy profile: Devin leads and implements; pi explores, verifies, and advises independently.",
      "dailyTurnBudgets": {
        "devin": 200,
        "pi": 400,
        "agy": 0
      },
      "roles": {
        "lead": {
          "cli": "devin",
          "model": "<devin-lead-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "devin",
          "pricing": {
            "relativeCost": 5.0
          }
        },
        "explore": {
          "cli": "pi",
          "model": "<pi-explore-model>",
          "thinking": "medium",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 1.0
          }
        },
        "coder": {
          "cli": "devin",
          "model": "<devin-coder-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "devin",
          "pricing": {
            "relativeCost": 3.0
          }
        },
        "verifier": {
          "cli": "pi",
          "model": "<pi-verifier-model>",
          "thinking": "max",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 1.5
          }
        },
        "advisor": {
          "cli": "pi",
          "model": "<pi-advisor-model>",
          "thinking": "high",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 8.0
          }
        }
      }
    }
  }
}
```

Field meanings:

| Field | Meaning | Practical guidance |
|---|---|---|
| `defaultProfile` | profile selected when no `--profile` override is supplied | use a profile key present in `profiles` |
| `profiles.<name>.description` | human-readable profile summary | keep it short and operational |
| `profiles.<name>.fallbackProfile` | optional safer/cheaper profile used when this profile exceeds its budget or cannot satisfy a role | reference another profile present in the same file |
| `profiles.<name>.dailyTurnBudgets` | per-CLI daily turn budget map for this profile | keep budgets with the profile they constrain; use `0` for intentionally disabled CLIs |
| `profiles.<name>.roles` | canonical role-slot map | exactly the five slots above are meaningful to the loader |
| `roles.<slot>.cli` | logical CLI adapter name | use the worker family the role will invoke |
| `roles.<slot>.bin` | optional executable name or path | prefer a stable binary name on `PATH`; absolute user-specific paths are not portable |
| `roles.<slot>.model` | exact model identifier for that CLI/provider | keep this explicit for critical roles; omit it only when the CLI default is intentional |
| `roles.<slot>.thinking` | reasoning effort/depth label understood by the adapter | use lower effort for cheap exploration and higher effort for risky implementation |
| `roles.<slot>.readonly` | whether the role is expected not to write | verifiers and advisors should normally be `true` |
| `roles.<slot>.onDemand` | whether the role may be launched only when needed | usually `true` for episodic verifier/advisor work |
| `roles.<slot>.permissionMode` | CLI permission posture | use the least powerful mode that can complete the role |
| `roles.<slot>.quotaBucket` | budget/accounting bucket | group roles that consume the same upstream quota |
| `roles.<slot>.pricing.relativeCost` | optional dimensionless relative cost weight used by cost-aware routing | do not replace it with per-million dollar keys; token prices belong in the central pricing file |

The recipes below are valid JSON skeletons. Replace `<...>` placeholders with the model identifiers approved in your environment. Do not invent private endpoint names or paste API keys into the roster; roster files are configuration, not secret storage.

## 3. Dynamic `θ_sharp` behavior

`dgate` routing compares the expected value of a sharp/solo route against split/delegate routes. When `--roster` or `--profile` is provided, that comparison is not purely static: roster capability, relative cost, role availability, and model assignment can move the effective `θ_sharp` threshold.

Operational consequence:

- a roster with a strong cheap coder can make sharp execution more attractive;
- a roster with expensive or unavailable coders can make splitting/verification more attractive;
- the same task can route differently under two profiles even when every other flag is identical.

Always compare route output with the exact roster you intend to use:

```bash
dg route   --task-kind multi_edit   --risk medium   --title "compare roster-sensitive routing"   --roster /path/to/repo/.herdr/roster.json   --profile zero-agy   --json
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
  "profiles": {
    "zero-agy": {
      "description": "Zero-agy profile: Devin leads and implements; pi explores, verifies, and advises independently.",
      "dailyTurnBudgets": {
        "devin": 200,
        "pi": 400,
        "agy": 0
      },
      "roles": {
        "lead": {
          "cli": "devin",
          "model": "<devin-lead-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "devin",
          "pricing": {
            "relativeCost": 5.0
          }
        },
        "explore": {
          "cli": "pi",
          "model": "<pi-explore-model>",
          "thinking": "medium",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 1.0
          }
        },
        "coder": {
          "cli": "devin",
          "model": "<devin-coder-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "devin",
          "pricing": {
            "relativeCost": 3.0
          }
        },
        "verifier": {
          "cli": "pi",
          "model": "<pi-verifier-model>",
          "thinking": "max",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 1.5
          }
        },
        "advisor": {
          "cli": "pi",
          "model": "<pi-advisor-model>",
          "thinking": "high",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 8.0
          }
        }
      }
    }
  }
}
```

## 6. Recipe 2 — `custom-agy-devin`

Use when `agy` is the preferred implementation CLI but verification should remain outside the agy family. This recipe also demonstrates the correct profile-level placement of `fallbackProfile`: `profiles.custom-agy-devin.fallbackProfile` points at the included `zero-agy` fallback profile.

```json
{
  "defaultProfile": "custom-agy-devin",
  "profiles": {
    "custom-agy-devin": {
      "description": "Hybrid profile: agy implements, Devin leads and verifies outside the agy family, pi explores and advises.",
      "fallbackProfile": "zero-agy",
      "dailyTurnBudgets": {
        "agy": 200,
        "devin": 120,
        "pi": 300
      },
      "roles": {
        "lead": {
          "cli": "devin",
          "model": "<devin-lead-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "devin",
          "pricing": {
            "relativeCost": 5.0
          }
        },
        "explore": {
          "cli": "pi",
          "model": "<pi-explore-model>",
          "thinking": "medium",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 1.0
          }
        },
        "coder": {
          "cli": "agy",
          "model": "<agy-coder-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "agy",
          "pricing": {
            "relativeCost": 3.0
          }
        },
        "verifier": {
          "cli": "devin",
          "model": "<devin-verifier-model>",
          "thinking": "max",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "devin",
          "pricing": {
            "relativeCost": 1.5
          }
        },
        "advisor": {
          "cli": "pi",
          "model": "<pi-advisor-model>",
          "thinking": "high",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 8.0
          }
        }
      }
    },
    "zero-agy": {
      "description": "Budget fallback for custom-agy-devin; keeps implementation and verification outside agy.",
      "dailyTurnBudgets": {
        "devin": 120,
        "pi": 240,
        "agy": 0
      },
      "roles": {
        "lead": {
          "cli": "devin",
          "model": "<devin-lead-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "devin",
          "pricing": {
            "relativeCost": 5.0
          }
        },
        "explore": {
          "cli": "pi",
          "model": "<pi-explore-model>",
          "thinking": "medium",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 1.0
          }
        },
        "coder": {
          "cli": "devin",
          "model": "<devin-coder-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "devin",
          "pricing": {
            "relativeCost": 3.0
          }
        },
        "verifier": {
          "cli": "pi",
          "model": "<pi-verifier-model>",
          "thinking": "max",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 1.5
          }
        },
        "advisor": {
          "cli": "pi",
          "model": "<pi-advisor-model>",
          "thinking": "high",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 8.0
          }
        }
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
  "profiles": {
    "claude-hybrid": {
      "description": "Claude implementation profile with Codex verification and pi exploration/advice.",
      "dailyTurnBudgets": {
        "claude": 200,
        "codex": 160,
        "pi": 300
      },
      "roles": {
        "lead": {
          "cli": "claude",
          "model": "<claude-lead-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "claude",
          "pricing": {
            "relativeCost": 5.0
          }
        },
        "explore": {
          "cli": "pi",
          "model": "<pi-explore-model>",
          "thinking": "medium",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 1.0
          }
        },
        "coder": {
          "cli": "claude",
          "model": "<claude-coder-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "claude",
          "pricing": {
            "relativeCost": 3.0
          }
        },
        "verifier": {
          "cli": "codex",
          "model": "<codex-verifier-model>",
          "thinking": "high",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "codex",
          "pricing": {
            "relativeCost": 1.5
          }
        },
        "advisor": {
          "cli": "pi",
          "model": "<pi-advisor-model>",
          "thinking": "high",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 8.0
          }
        }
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
  "profiles": {
    "codex-only": {
      "description": "Codex-only paid coding CLI profile; verification and advice remain outside the Codex family.",
      "dailyTurnBudgets": {
        "codex": 240,
        "pi": 300,
        "claude": 0,
        "devin": 0,
        "agy": 0
      },
      "roles": {
        "lead": {
          "cli": "codex",
          "model": "<codex-lead-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "codex",
          "pricing": {
            "relativeCost": 5.0
          }
        },
        "explore": {
          "cli": "codex",
          "model": "<codex-explore-model>",
          "thinking": "medium",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "codex",
          "pricing": {
            "relativeCost": 1.0
          }
        },
        "coder": {
          "cli": "codex",
          "model": "<codex-coder-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "codex",
          "pricing": {
            "relativeCost": 3.0
          }
        },
        "verifier": {
          "cli": "pi",
          "model": "<pi-verifier-model>",
          "thinking": "max",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 1.5
          }
        },
        "advisor": {
          "cli": "pi",
          "model": "<pi-advisor-model>",
          "thinking": "high",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 8.0
          }
        }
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
  "profiles": {
    "devin-pi-verifier": {
      "description": "Devin implementation profile with pi as the independent read-only verification surface.",
      "dailyTurnBudgets": {
        "devin": 240,
        "pi": 400
      },
      "roles": {
        "lead": {
          "cli": "devin",
          "model": "<devin-lead-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "devin",
          "pricing": {
            "relativeCost": 5.0
          }
        },
        "explore": {
          "cli": "pi",
          "model": "<pi-explore-model>",
          "thinking": "medium",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 1.0
          }
        },
        "coder": {
          "cli": "devin",
          "model": "<devin-coder-model>",
          "thinking": "high",
          "readonly": false,
          "onDemand": true,
          "permissionMode": "auto",
          "quotaBucket": "devin",
          "pricing": {
            "relativeCost": 3.0
          }
        },
        "verifier": {
          "cli": "pi",
          "model": "<pi-verifier-model>",
          "thinking": "max",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 1.5
          }
        },
        "advisor": {
          "cli": "pi",
          "model": "<pi-advisor-model>",
          "thinking": "high",
          "readonly": true,
          "onDemand": true,
          "quotaBucket": "pi",
          "pricing": {
            "relativeCost": 8.0
          }
        }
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
DECISION_API=off dg route   --task-kind multi_edit   --risk medium   --title "validate roster"   --roster /path/to/repo/.herdr/roster.json   --profile devin-pi-verifier   --json
```

Validation checklist:

- JSON parses;
- `defaultProfile` names an existing profile;
- every role slot used by the workflow exists under `profiles.<name>.roles`;
- only the five canonical slots (`lead`, `explore`, `coder`, `verifier`, `advisor`) are used for runtime bindings;
- every referenced binary is actually installed or intentionally optional;
- verifier family differs from coder family;
- read-only roles are marked read-only;
- quota buckets match real upstream accounts;
- `fallbackProfile` and `dailyTurnBudgets`, when present, are inside the profile they govern;
- no secrets or personal local paths were written into the roster.

## 11. Cost & limits configuration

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

- keep provider/model keys in the central pricing file aligned with roster `cli` and `model` values;
- include cache-read/cache-write prices when your provider exposes them;
- use roster `pricing.relativeCost` only as a relative routing weight, not as a dollar-denominated token price;
- treat zero prices as “unknown/free for this exercise,” not proof that usage is actually free;
- do not put API keys in pricing files.

Repo-specific operational limits live in:

```text
.herdr/limits.json
```

Start from [limits.sample.json](../limits.sample.json). The parsed keys are `maxWorktrees` (or its `max_worktrees` alias) and optional `writeRoots` (or `write_roots`).

The worktree cap can also be influenced by:

```bash
export DGATE_MAX_WORKTREES=4
```

Use limits as hard operational boundaries, not aspirations. If a plan requires more parallel worktrees than the cap, split the plan into waves.

## 12. Common failure modes

| Symptom | Cause | Fix |
|---|---|---|
| route does not change after editing global roster | a repo roster or explicit `--roster` has higher precedence | print/inspect the effective path you intend; use explicit `--roster` in tests |
| role bindings silently fall back to defaults | role keys were placed directly under `profiles.<name>` instead of `profiles.<name>.roles` | nest `lead`, `explore`, `coder`, `verifier`, and `advisor` under `roles` |
| custom role slot appears to do nothing | only the five canonical slots are loaded; unknown keys are silently ignored | move the binding to the closest canonical slot or pass the override through the supported CLI surface |
| verifier repeats coder mistake | same model family used for both roles | change verifier to a heterogeneous family |
| verifier edits files | `readonly` not set or permission mode too broad | set `readonly: true` and a read-only permission posture |
| cost report is zero or misleading | missing/incomplete central pricing table | update `pricing.json` from the sample and rerun stats |
| worker quota exhausted too early | shared quota bucket not represented | group roles under the correct `quotaBucket` and lower the profile-level `dailyTurnBudgets` |
| profile works locally but not in repo automation | automation uses repo-local roster instead of global roster | copy intentional settings into `<repo>/.herdr/roster.json` or pass `--roster` |

Next: [Pipeline and merge train](./pipeline-and-merge-train.md) for deterministic lifecycle automation, or [Security and guard hooks](./security-and-guard-hooks.md) for enforcement boundaries.
