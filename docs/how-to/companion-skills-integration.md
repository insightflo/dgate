[Docs Hub](../README.md) · [Workflow](../WORKFLOW.md) · [dgate Skill](../../skills/dgate/SKILL.md)

# How to Integrate Companion Skills without Overlap

`dgate` is **100% optional-component friendly**: it works completely standalone with zero external skills. You can clone it, build it, route tasks, record outcomes, inspect stats, monitor state, run the web dashboard, and use deterministic pipelines without installing any companion system.

Companion skills are useful only when you want a larger operating system around `dgate`. The rule is simple:

> Let each tool own the lifecycle phase it is designed for. Do not let two tools simultaneously own task decomposition, routing, or completion judgment.

## 1. Non-overlapping role boundary table

| Tool | Owns | Does not own | Typical artifacts / surfaces |
|---|---|---|---|
| `dgate` | routing, dispatch planning, wrap/watchdogs, telemetry, verdict backpropagation, deterministic pipeline state, monitoring | initial product specification, long-lived product TODO taxonomy, repeated-failure diagnosis | SQLite state, `dg` commands, TUI/GUI/Web dashboards |
| `sdd-tool` | new project or initial feature specification and task breakdown | runtime worker routing, verdicts, merge safety | `.sdd/` specification and task files |
| `todo-flow` | ongoing tracks/watch records on mature codebases | model routing, worker watchdogs, merge train | `.todo-flow/` tracks and watch state |
| `mistology` | mistake ontology, consistency contracts, impact lookup, reusable canonical lessons | dispatching workers or deciding implementation route | mistake/canon entries and search/impact output |
| `effort-router` | task size/effort tiering such as S/M/L/XL | `dgate` route execution and worker telemetry | effort tier recommendation |
| `neverstuck` | diagnosis after repeated failure loops or forced-split patterns | first-pass routing or ordinary task planning | rewritten diagnosis / escape plan |
| `hc` / `herdr` | optional multi-CLI terminal/session multiplexing and supervision | product specification or deterministic route scoring | named interactive/background sessions |

If a tool is not installed, nothing in the core `dgate` workflow breaks.

## 2. Recommended lifecycle flow

### Phase A — Frame a new project or feature

Use `sdd-tool` when you are starting a new project or a large feature whose requirements are not yet stable:

```text
/sdd-constitution
/sdd-spec
/sdd-plan
/sdd-tasks
```

Some operators start with `/sdd-start` when they want the full guided entry point. The outputs belong in `.sdd/`.

Boundary rule: once tasks exist, do not ask `sdd-tool` to manage live worker execution. Hand implementation scope to `dgate` briefs, dispatch/pipeline, and verification.

### Phase B — Maintain ongoing work on a mature codebase

Use `todo-flow` when the repository already has a durable stream of maintenance, refactors, feature tracks, or watch items:

```text
.todo-flow/
```

Boundary rule: `todo-flow` can describe what should happen and why; `dgate` decides how a specific implementation unit is routed, wrapped, verified, and merged.

### Phase C — Route and execute a bounded unit

Use `dgate` for the execution control plane:

```bash
dg route --task-kind multi_edit --risk medium --title "bounded unit" --json
```

Then, depending on scale:

- solo local edit;
- `dg dispatch` plus strict brief;
- `dg wrap` worker supervision;
- `dg pipeline` deterministic transitions;
- heterogeneous verifier verdict;
- `dg backprop`;
- merge train or human landing.

### Phase D — Diagnose repeated failure

Use `neverstuck` only when failure is repetitive, not as a first-response router.

Signals that justify it:

- the same fix class failed three or more times;
- `forced_split` keeps recurring;
- a fix works once and regresses;
- a constant or threshold is being tuned without a derivation.

Boundary rule: `neverstuck` produces diagnosis and a new hypothesis. It does not replace verification or make a failing verdict pass.

### Phase E — Record reusable mistakes and contracts

Use `mistology` around shared helpers, repeated mistakes, and completion checks:

```bash
mistology search -b "dgate routing or verifier failure"
mistology impact "contract or module being changed"
```

After a verified fix or reusable standard emerges, record it through the appropriate `new` or `canon` flow in your local mistology setup.

Boundary rule: mistology stores organizational memory. It does not execute or adjudicate the current implementation by itself.

## 3. `effort-router` and `DECISION_API` non-collision rule

`effort-router` and `DECISION_API` both mention decision-making, but they operate at different layers:

| Layer | Owner | Question answered |
|---|---|---|
| effort sizing | `effort-router` | How large/uncertain/risky is this unit of work: S/M/L/XL? |
| execution routing | `dgate` routing / optional `DECISION_API` | Should this exact unit run solo, split, delegate, verify, or escalate? |

Do not use `effort-router` output as a substitute for `dg route`, `dg gate`, or a verdict. Conversely, do not ask the external Decision API to decide your repository's planning granularity.

A clean sequence is:

1. use `effort-router` or human judgment to decide whether a task is too large;
2. split it into a bounded implementation unit;
3. write a strict brief;
4. let `dgate` route and execute that unit;
5. verify and backpropagate evidence.

## 4. `hc` / `herdr` as optional session infrastructure

`hc`/`herdr` are the optional multi-CLI terminal multiplexing layer. They are valuable when you need:

- background worker sessions;
- attach/read/wait semantics;
- long-running monitor sessions;
- controlled multi-agent interactive operation.

They are not required for:

- `dg route`;
- `dg record` / `dg stats` / `dg report`;
- `dgate-tui --demo --snapshot`;
- loopback `dg serve` inspection;
- deterministic pipeline state transitions that do not launch workers.

This is why the [Zero-`hc` solo onboarding](../tutorials/zero-hc-solo-onboarding.md) path exists.

## 5. How setup evaluates companions

The read-only environment report is:

```bash
dg setup --check --json
```

The JSON includes `companionAdvice` with verdicts such as:

- `recommended` — a companion appears useful but is not currently detected;
- `already_installed` — the companion is detected or already wired.

Treat this as advisory, not a requirement. A `recommended` verdict does not mean core `dgate` is broken, and an `already_installed` verdict does not mean the companion is appropriate for every repository.

Useful interpretation examples:

| Situation | Correct response |
|---|---|
| `sdd-tool` recommended for a greenfield repo | consider specification decomposition before dispatch |
| `todo-flow` already installed in a mature repo | use it for durable tracks, but keep `dgate` for execution control |
| `mistology` recommended after repeated mistakes | record verified lessons; do not treat memory as verification |
| `hc` not present | use zero-`hc` mode or install it only when session orchestration is needed |

## 6. Integration patterns that stay clean

### 6.1 Greenfield feature

```text
sdd-tool spec/plan/tasks
        ↓
select one bounded task
        ↓
strict dgate brief
        ↓
dg route / dg dispatch / dg pipeline
        ↓
heterogeneous verification
        ↓
backprop + report
```

### 6.2 Mature maintenance track

```text
todo-flow track
        ↓
pick one conditionally ready item
        ↓
strict dgate brief with file:line anchors
        ↓
worker execution + verdict
        ↓
todo-flow status update by the human/owner process
```

### 6.3 Repeated-failure repair

```text
failed verifier or repeated loop
        ↓
mistology search -b
        ↓
neverstuck diagnosis if repetition threshold met
        ↓
new narrow brief with new evidence/hypothesis
        ↓
fresh verification, not verdict reuse
```

### 6.4 Cost-aware scaling

```text
effort sizing / scope split
        ↓
roster-aware dg route
        ↓
dg suggest-sublead / dg suggest-session
        ↓
dg stats --cost --timing
        ↓
adjust roster, scope, or parallelism
```

## 7. Anti-patterns

| Anti-pattern | Why it is harmful | Better pattern |
|---|---|---|
| letting `sdd-tool` and `dgate` both rewrite task scope during execution | duplicated authority and drifting acceptance criteria | freeze scope in the brief; revise through explicit replanning |
| using `todo-flow` as a worker dispatcher | no runtime watchdog/telemetry/verdict contract | keep tracks in todo-flow and execution in `dgate` |
| asking `neverstuck` on the first failure | expensive and too early | use after repeated same-class failures |
| treating `mistology` memory as proof | memory is evidence, not current verification | rerun relevant checks and verdicts |
| using same-family coder and verifier because one CLI is convenient | shared blind spots | enforce heterogeneous verification in roster |
| installing every companion by default | more moving parts, more state, unclear ownership | install only when a lifecycle gap actually exists |

## 8. Minimal standalone baseline

If you want the simplest correct setup, use only this:

```bash
dg setup --check --json
dg route --task-kind single_edit --risk low --title "small bounded task" --json
dg stats --cost --timing --days 7
```

Add components only when a concrete need appears:

| Need | Add |
|---|---|
| initial product/feature decomposition | `sdd-tool` |
| durable mature-repo work tracking | `todo-flow` |
| repeated implementation failure diagnosis | `neverstuck` |
| reusable mistake/consistency memory | `mistology` |
| pre-routing size discipline | `effort-router` |
| interactive/background multi-CLI sessions | `hc` / `herdr` |

## 9. Decision checklist

Before adding any companion, ask:

1. What lifecycle gap is missing right now?
2. Which artifact will own that gap?
3. Which tool is explicitly forbidden from owning it?
4. Will the added state survive a session restart?
5. Can `dgate` still route, verify, and report independently?

If you cannot answer those questions, stay standalone. Standalone is a supported operating mode, not a degraded demo.

Next reference points:

- [Zero-`hc` solo onboarding](../tutorials/zero-hc-solo-onboarding.md)
- [First parallel run](../tutorials/first-parallel-run.md)
- [Roster and models](./roster-and-models.md)
- [Pipeline and merge train](./pipeline-and-merge-train.md)
- [Security and guard hooks](./security-and-guard-hooks.md)
