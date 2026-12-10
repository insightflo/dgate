# dgate Documentation Hub

> One entry point for learning, operating, and integrating `dgate`: the Rust v2 empirical multi-agent orchestrator with a pre-Lead Decision Gate, 0-turn `sharp` routing, and a 0-token sublead pipeline.

This hub follows the four Diátaxis quadrants: **Tutorials** teach by doing, **How-To Guides** solve operational tasks, **Reference** documents exact contracts, and **Explanation** builds the mental model. Korean readers can start with [README.ko.md](../README.ko.md); the English root README is [README.md](../README.md).

## Reader Personas

- **First-time user** — wants a safe, minimal installation and a first visible dashboard.
- **Solo developer without `hc`** — wants monitoring, routing, wrapping, statistics, and checkpoints without the `herdr` session controller.
- **Multi-CLI Team Lead** — wants parallel isolated workers, verifier backpropagation, and merge serialization.
- **Remote/Web Operator** — wants the localhost SSE dashboard, reverse-proxy exposure, Cloudflare Access, and auto-wake controls.
- **AI Agent Integrator** — wants machine-readable commands, environment variables, exit codes, safety invariants, and concise repository context.

## Choose Your Path in 30 Seconds

| Adoption path | Reader persona | Goal | Prerequisites | Target-repo files modified | First command | Next guide |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **Monitor-Only** | First-time user, Solo developer without `hc` | Observe local telemetry, processes, TODOs, and filesystem footprint | Rust + git; no `hc` required | **0** | `dgate-tui --demo` or `dg serve --port 4747` | [TUI & GUI Monitoring](how-to/tui-and-gui-monitoring.md) |
| **Router-Only** | Solo developer without `hc`, AI Agent Integrator | Use local EWMA Beta routing, manual wrapping, cost/timing stats, and reports | Rust + git; no `hc` required | **0** | `dg route --task-kind explore_read` | [Zero-hc Solo Onboarding](tutorials/zero-hc-solo-onboarding.md) |
| **Full Multi-CLI Orchestrator** | Multi-CLI Team Lead | Dispatch parallel workers, run the 0-token pipeline, verify independently, and merge serially | Rust + git + `hc` + at least one coding CLI | **0 by default; opt-in 2** when `dg setup --repo <dir>` installs `.agents/hooks.json` plus the managed `AGENTS.md` contract block | `dg dispatch --task-kind multi_edit --repo . --dry-run` | [First Parallel Run](tutorials/first-parallel-run.md) |
| **Web Remote Ops** | Remote/Web Operator | Run the local SSE dashboard and optionally expose it through a reverse proxy with Cloudflare Access | Rust + git; `hc` only for Lead Console/control actions | **0 by default; opt-in 2** only if you also install repo guards | `dg serve --port 4747` | [Web Dashboard & Remote Access](how-to/web-dashboard-and-remote.md) |

`dgate` is deliberately non-invasive: Modules 1–2 modify zero files in the target repository. Repo guard installation is explicit opt-in through `dg setup --repo <dir>`.

## 5-Step First-Day Verification Checklist

Run these five checks in order. Use `./target/release/dg` instead of `dg` if you have not installed the optional global wrappers.

| Step | Command | Expected result |
| :--- | :--- | :--- |
| 1 | `cargo build --release --workspace` | Builds `dg`, `dgate`, `dgate-tui`, and `dgate-gui`. |
| 2 | `dg setup --check --json` | Prints a read-only environment report as JSON; makes zero writes. |
| 3 | `dg dispatch --task-kind explore_read --repo . --dry-run --json` | Rehearses orchestration against an in-memory database without spawning workers. If `strict` dispatch mode is enabled, also pass `--brief-file <path>`. |
| 4 | `dgate-tui --demo --snapshot` | Prints a static demo dashboard frame without requiring a database or `hc`. |
| 5 | `dg serve --port 4747` | Starts the localhost-only SSE dashboard at `127.0.0.1:4747`; stop with `Ctrl+C`. |

If any step fails, jump to [Troubleshooting](reference/troubleshooting.md) and compare the exact exit code in [Exit Codes](reference/exit-codes.md).

## Tutorials — Learn by Doing

| Guide | Reader persona | What you will complete |
| :--- | :--- | :--- |
| [Getting Started](tutorials/getting-started.md) | First-time user | Build the workspace, inspect the environment, open a dashboard, and run the first safe rehearsal. |
| [Zero-hc Solo Onboarding](tutorials/zero-hc-solo-onboarding.md) | Solo developer without `hc` | Use routing, wrapping, stats, checkpoints, TUI, and web monitoring with no `herdr` dependency. |
| [First Parallel Run](tutorials/first-parallel-run.md) | Multi-CLI Team Lead | Prepare a roster, validate briefs, dry-run dispatch, run isolated worktrees, verify, and merge. |

## How-To Guides — Solve an Operational Task

| Guide | Reader persona | Operational outcome |
| :--- | :--- | :--- |
| [TUI & GUI Monitoring](how-to/tui-and-gui-monitoring.md) | First-time user, Solo developer without `hc` | Use `dgate-tui` and the optional GPUI desktop app, including exact keybindings and platform caveats. |
| [Web Dashboard & Remote Access](how-to/web-dashboard-and-remote.md) | Remote/Web Operator | Run `dg serve`, scope tabs, SSE, Cloudflare Access, auto-wake, and safe remote exposure. |
| [Roster & Models](how-to/roster-and-models.md) | Multi-CLI Team Lead | Configure role slots, profiles, quotas, model overrides, and roster precedence. |
| [Pipeline & Merge Train](how-to/pipeline-and-merge-train.md) | Multi-CLI Team Lead | Operate the deterministic sublead pipeline and serialize ready PR merges. |
| [Security & Guard Hooks](how-to/security-and-guard-hooks.md) | Multi-CLI Team Lead, Remote/Web Operator | Install opt-in repo guards, tune write roots/worktree caps, and handle checkpoints safely. |
| [Companion Skills Integration](how-to/companion-skills-integration.md) | AI Agent Integrator | Combine `dgate` with companion task-authoring and validation workflows without overlapping responsibilities. |

## Reference — Exact Contracts

| Reference | Reader persona | Contents |
| :--- | :--- | :--- |
| [CLI Reference](reference/cli-reference.md) | AI Agent Integrator | All 30 `dg` subcommands, syntax, key flags, and command-specific notes. |
| [Environment Variables](reference/environment-variables.md) | AI Agent Integrator, Remote/Web Operator | Categorized `DGATE_*`, `HERDR_*`, Decision API, serve, and binary/tooling variables. |
| [Exit Codes](reference/exit-codes.md) | AI Agent Integrator | Exit codes `0`–`4`, including checkpoint gate `4` and escalation/backprop gate `3`. |
| [Configuration Schemas](reference/configuration-schemas.md) | AI Agent Integrator | Roster, limits, pricing, verdict, brief, and pipeline-state schemas. |
| [Troubleshooting](reference/troubleshooting.md) | All personas | Symptom → cause → quick fix for install, DB, dispatch, TUI/GUI, serve, and checkpoint failures. |

## Explanation — Build the Mental Model

| Document | Reader persona | Why read it |
| :--- | :--- | :--- |
| [Architecture & Mental Model](explanation/architecture-and-mental-model.md) | All personas | Understand Layer 0 routing, Lead/Swarm/Verifier/Advisor separation, EWMA Beta, SSOT, and the 0-token pipeline. |

## What Works Without `hc`?

**Status meanings:** **Works standalone without `hc`** = the documented command surface runs without the `herdr` controller, though ordinary prerequisites such as Rust, git, or a selected coding CLI may still apply. **Enhanced with `hc`** = a useful local/read-only/dry-run path exists without `hc`, while background session control or live multi-worker operation requires it. **Requires `hc`** = the command's primary function is `hc` session control.

Rows in the command matrix use bare subcommand names; invoke them as `dg <subcommand>`.

| Surface | Status without `hc` | Practical note |
| :--- | :--- | :--- |
| `route` | Works standalone without `hc` | Local EWMA Beta posterior and optional Decision API shadow evaluation. |
| `gate` | Works standalone without `hc` | Route/tool-class gate evaluation and hard-guard checks. |
| `close` | Works standalone without `hc` | Closes a fork in the local SQLite SSOT. |
| `touch` | Works standalone without `hc` | Refreshes fork heartbeat TTL. |
| `record` | Works standalone without `hc` | Writes one manual telemetry sample. |
| `backprop` | Works standalone without `hc` | Applies verdict files fail-closed; no session control required. |
| `attempt` | Works standalone without `hc` | Reads or bumps fork generation/attempt fencing. |
| `retro` | Works standalone without `hc` | Generates a redacted retrospective from local evidence. |
| `reconcile` | Requires `hc` | Matches finished `hc` terminals with open forks. |
| `settle-orphans` | Enhanced with `hc` | Can settle TTL-expired orphans with `--no-hc`; `hc` improves terminal reconciliation. |
| `todo-location` | Works standalone without `hc` | Registers, shows, or clears the repository TODO path. |
| `wrap` | Works standalone without `hc` | Wraps any child command with watchdogs, retry, artifact contracts, and telemetry. |
| `compact` | Works standalone without `hc` | Compacts the local SQLite decision database. |
| `stats` | Works standalone without `hc` | Reads cost and timing telemetry. |
| `checkpoint` | Works standalone without `hc` | Creates, verifies, and restores git-native snapshots. |
| `worktree` | Works standalone without `hc` | Checkpoint-gated worktree removal; `exit 4` blocks unsafe deletion. |
| `report` | Works standalone without `hc` | Read-only rule-candidate report. |
| `hook` | Works standalone without `hc` | Local guard/collect hook endpoint used by agent runtimes. |
| `setup` | Works standalone without `hc` | Detects what is installed; `hc` absence is reported, not fatal. |
| `dispatch` | Enhanced with `hc` | `--dry-run` rehearses locally; live background worker dispatch requires `hc`. |
| `dispatch-mode` | Works standalone without `hc` | Reads or sets `off`/`strict`; enforcement affects orchestrated wraps. |
| `explore` | Enhanced with `hc` | Foreground exploration can use a local coding CLI; `--bg` parallel execution uses `hc run --bg`. |
| `send` | Requires `hc` | Sends verified messages to an `hc` terminal. |
| `reap` | Requires `hc` | Reaps idle finished `hc` terminals. |
| `suggest-sublead` | Works standalone without `hc` | 0-LLM parallel partitioning recommendation. |
| `suggest-session` | Works standalone without `hc` | 0-LLM ephemeral-vs-warm session lifecycle decision. |
| `pipeline` | Enhanced with `hc` | `init`, `step`, and `status` are local state operations; `pipeline run` drives live workers through `hc`. |
| `merge-train` | Works standalone without `hc` | Operates on ready PRs and CI state; repository hosting credentials may still be required, but `hc` is not the merge primitive. |
| `footprint` | Works standalone without `hc` | Scans filesystem growth and scope drift; worker attribution is richer when orchestrated workers are present. |
| `serve` | Enhanced with `hc` | Read-only dashboard, OS process observation, TODOs, and footprint work standalone; Lead Console/send/control actions require `hc`. |
| `dgate-tui` | Works standalone without `hc` | Read-only terminal dashboard with demo/snapshot modes. |
| `dgate-gui` | Enhanced with `hc` | Monitoring works standalone; confirmed worker stop invokes `hc kill`. |
| `dg serve` web surface | Enhanced with `hc` | Binds to `127.0.0.1` by default; remote exposure is a reverse-proxy decision and should be protected by Cloudflare Access. |

## Documentation Sitemap

Status tags: **Active** = current user/operator documentation; **Reference** = exact contract or supporting reference; **Sample** = copy/adaptation example; **Historical Design** = design evidence kept for context rather than the primary onboarding path.

| Path | Status | Audience / purpose |
| :--- | :--- | :--- |
| [README.md](../README.md) | Active | English project overview, quick start, architecture, security, roster, and manuals hub. |
| [README.ko.md](../README.ko.md) | Active | Korean mirror with strict H2 parity. |
| [docs/README.md](README.md) | Active | This Diátaxis documentation hub. |
| [llms.txt](../llms.txt) | Active | Concise LLM-ready project brief and curated links. |
| [llms-full.txt](../llms-full.txt) | Active | Comprehensive single-file LLM-ready manual. |
| [docs/tutorials/getting-started.md](tutorials/getting-started.md) | Active | First-time installation and safe first run. |
| [docs/tutorials/zero-hc-solo-onboarding.md](tutorials/zero-hc-solo-onboarding.md) | Active | Solo onboarding path without `hc`. |
| [docs/tutorials/first-parallel-run.md](tutorials/first-parallel-run.md) | Active | First full multi-worker orchestration run. |
| [docs/how-to/tui-and-gui-monitoring.md](how-to/tui-and-gui-monitoring.md) | Active | TUI/GUI monitoring operations. |
| [docs/how-to/web-dashboard-and-remote.md](how-to/web-dashboard-and-remote.md) | Active | Web dashboard, reverse proxy, Cloudflare Access, and auto-wake. |
| [docs/how-to/roster-and-models.md](how-to/roster-and-models.md) | Active | Roster/model operations. |
| [docs/how-to/pipeline-and-merge-train.md](how-to/pipeline-and-merge-train.md) | Active | Pipeline and merge-train operations. |
| [docs/how-to/security-and-guard-hooks.md](how-to/security-and-guard-hooks.md) | Active | Guard hooks and isolation operations. |
| [docs/how-to/companion-skills-integration.md](how-to/companion-skills-integration.md) | Active | Companion skill integration boundaries. |
| [docs/reference/cli-reference.md](reference/cli-reference.md) | Reference | Exact CLI syntax and flags. |
| [docs/reference/environment-variables.md](reference/environment-variables.md) | Reference | Exact environment-variable contracts. |
| [docs/reference/exit-codes.md](reference/exit-codes.md) | Reference | Exact exit-code contract. |
| [docs/reference/configuration-schemas.md](reference/configuration-schemas.md) | Reference | Configuration and verdict schemas. |
| [docs/reference/troubleshooting.md](reference/troubleshooting.md) | Reference | Failure diagnosis and quick fixes. |
| [docs/explanation/architecture-and-mental-model.md](explanation/architecture-and-mental-model.md) | Active | Architecture and mental model explanation. |
| [docs/WORKFLOW.md](WORKFLOW.md) | Active | Full multi-PR orchestration workflow. |
| [docs/autonomous-run-contract.md](autonomous-run-contract.md) | Active | Long autonomous run execution contract. |
| [docs/decision-gate-references.md](decision-gate-references.md) | Reference | Decision Gate research and implementation references. |
| [docs/harness-evolution-references.md](harness-evolution-references.md) | Historical Design | Harness evolution background. |
| [docs/loopforge-analysis.md](loopforge-analysis.md) | Historical Design | LoopForge analysis informing guardrail design. |
| [docs/loopforge-arch-hydrogen.md](loopforge-arch-hydrogen.md) | Historical Design | LoopForge architecture study. |
| [docs/loopforge-references.md](loopforge-references.md) | Reference | LoopForge reference summary. |
| [docs/sublead-design.md](sublead-design.md) | Historical Design | Sublead partitioning design background. |
| [docs/sublead-pipeline-design.md](sublead-pipeline-design.md) | Historical Design | 0-token pipeline design background. |
| [docs/v2-ssot-migration.md](v2-ssot-migration.md) | Reference | Rust v2 single-source-of-truth migration note. |
| [docs/verifier-brief-template.md](verifier-brief-template.md) | Reference | Strict worker/verifier brief template. |
| [docs/limits.sample.json](limits.sample.json) | Sample | Example `.herdr/limits.json` resource limits. |
| [docs/pricing.sample.json](pricing.sample.json) | Sample | Example pricing table for cost-aware routing/reporting. |
| [.herdr/roles/lead.md](../.herdr/roles/lead.md) | Active | Korean lead-agent operating role. |
| [.herdr/roles/verifier.md](../.herdr/roles/verifier.md) | Active | Korean independent-verifier role. |
| [.herdr/roles/carbon.md](../.herdr/roles/carbon.md) | Active | Korean advisor/carbon role. |
| [.herdr/roles/explore.md](../.herdr/roles/explore.md) | Active | Korean readonly explore role. |
| [.herdr/roster.example.json](../.herdr/roster.example.json) | Sample | Concrete roster schema example. |
| [skills/dgate/SKILL.md](../skills/dgate/SKILL.md) | Active | Agent-facing `dgate` skill contract. |
| [skills/dgate/AGENTS-BLOCK.md](../skills/dgate/AGENTS-BLOCK.md) | Active | Managed agent instructions block used by repo integration. |

## Bilingual Guide & Documentation Parity Rules

- `README.md` and `README.ko.md` must keep strict H2-section parity: the same number and order of H2 sections, with equivalent content in English and Korean.
- `docs/` is English-first so operators and coding agents share one exact command/reference vocabulary. Korean terms or keybindings may be included where they reduce ambiguity, such as the TUI `ㅂ` quit alias.
- `skills/dgate/` and `.herdr/roles/` are Korean agent-facing operational contracts; preserve protocol keys, role names, command names, and source identifiers exactly when editing them.
- Do not introduce personal absolute paths, private network addresses, email addresses, credentials, or API keys into documentation. Use `~/`, `<repo>`, `<aud>`, or similarly neutral placeholders.
- After editing onboarding documentation, run:

```bash
./scripts/onboarding_gate.sh
node --test tests/onboarding-docs.test.ts
```

## Glossary & Legacy Codenames

| Term | Meaning |
| :--- | :--- |
| `herdr-quad` | Historical v1 configuration namespace. `dgate` v2 still reads `~/.config/herdr-quad/` for backwards compatibility; it is not a separate product database. |
| Argon / Carbon / Neon | Legacy role codenames: Argon ≈ Lead, Carbon ≈ Advisor, Neon ≈ Verifier. Current documentation prefers the explicit role names. |
| `fork` | A durable routing/orchestration unit in the SQLite SSOT. Forks carry ownership, outcome, generation/attempt fencing, heartbeat TTL, and verdict state. |
| `sharp` vs `split` | `sharp` sends a proven low-risk task directly to a readonly worker with 0 Lead LLM turns; `split` escalates planning/execution ownership to the Lead. |
| `backprop` | Fail-closed propagation of verifier failure or structured verdict evidence back to the source fork and subsequent retry planning. |
| EWMA Beta | Exponentially weighted Beta posterior over observed route/tool-class outcomes; it produces the empirical probability used by the Decision Gate. |
| SSOT | Single source of truth. In `dgate`, the primary runtime SSOT is the local SQLite decision database, normally `~/.local/state/dgate/decision.db`. |
| `door: one-way` / `door: two-way` | Brief merge-danger contract. `one-way` means the work should not expect upstream reconciliation; `two-way` means downstream changes may need review/merge coordination. |
| `strict` dispatch mode | Enforcement mode for `delegate_swarm` wraps: dispatch must go through the governed `dg dispatch` path rather than ad hoc worker spawning. |

## Machine-Readable Entry Points

- Use [llms.txt](../llms.txt) when an LLM needs a concise orientation under a small context budget.
- Use [llms-full.txt](../llms-full.txt) when an LLM needs the complete operational manual in one file.
- Use this hub when a human needs to choose a learning path or locate the authoritative document for a task.
