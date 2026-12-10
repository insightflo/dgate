# Architecture and Mental Model

[← Docs Hub](../README.md) · [CLI Reference](../reference/cli-reference.md) · [Environment Variables](../reference/environment-variables.md) · [Exit Codes](../reference/exit-codes.md) · [Configuration Schemas](../reference/configuration-schemas.md) · [Troubleshooting](../reference/troubleshooting.md)

This page explains **why dgate exists**, how its routing probability works, which rules are hard guarantees, and how the Rust v2 binaries fit together. It is conceptual rather than a line-by-line code tour.

## The problem: many agents, uneven risk

Multi-agent orchestration is useful, but it is expensive. If every trivial read-only lookup spawns isolated workers, checkpoints, independent verification, and merge machinery, the control system costs more than the work. If every risky edit is handled as a casual shell command, the system loses isolation, evidence, and recovery.

dgate exists to separate those cases:

- **Cheap, reversible, read-oriented work** should stay fast.
- **Risky writes** should happen in isolated worktrees.
- **Independent verification** should close the loop before protected completion or merge.
- **Operational state** should be durable enough to recover from crashes, rate limits, terminal loss, and worker stalls.

The central mental model is therefore not “an agent runner.” It is a **risk-priced control plane**:

```text
task evidence + policy + history
        ↓
routing decision
        ↓
sharp path or split/isolated path
        ↓
instrumented execution
        ↓
verification and backpropagation
        ↓
better future routing evidence
```

## Sharp versus split routing

The routing layer classifies work into two broad postures:

### Sharp path

A task is suitable for the sharp path when it is low-risk, narrow, and does not need the full split/isolation apparatus. Typical examples are read-oriented inspection, simple status queries, or work whose consequences are bounded and easily reversible.

The purpose of the sharp path is to avoid unnecessary orchestration overhead.

### Split path

A task enters the split path when risk, write scope, explicit policy, or low confidence means a single unverified actor is not acceptable. The split path can involve:

- a fork identity;
- an isolated worktree;
- role-separated workers;
- verdict-producing independent verification;
- checkpointed cleanup;
- backpropagation into routing evidence.

The purpose of the split path is **not** to make work look sophisticated. It is to contain blast radius and create evidence that can survive failure.

## Probability-gated orchestration

dgate uses probability-gated routing because task risk is uncertain. A static rule such as “always use the biggest workflow” or “never use isolation” cannot respond to evidence. The system therefore estimates the probability that a sharp route is adequate and compares that estimate with a threshold.

### The threshold `θ_sharp`

The sharp threshold is written as `θ_sharp` (“theta sharp”). Its default policy value is `0.70` unless roster-derived configuration changes it.

Conceptually:

```text
if confidence_sharp ≥ θ_sharp:
    choose sharp routing
else:
    choose split/protected routing
```

A higher threshold means “only sharp-route when confidence is strong.” A lower threshold means more tasks can avoid orchestration overhead, but more borderline work may be under-protected.

The threshold is not a moral score or a measure of task importance. It is an operating point on a safety/efficiency tradeoff.

### Beta posterior intuition

Binary outcomes — route was sufficient or not sufficient — are naturally represented with a Beta distribution. A Beta posterior has two evidence counts:

- `α` (“alpha”): accumulated success evidence
- `β` (“beta”): accumulated failure evidence

The posterior mean is:

```text
mean = α / (α + β)
```

At a mental-model level, each routing outcome updates the evidence. Success increases success mass; failure increases failure mass. The more evidence exists, the less a single outcome should swing the estimate.

### EWMA intuition

dgate also cares about recency. Worker models, CLIs, repositories, and workflows change. Old evidence should not count exactly like new evidence. Exponentially weighted moving average (EWMA) logic gives recent outcomes more influence than older outcomes.

A conceptual recency weighting can be written as:

```text
w_i = λ^age_i       where 0 < λ ≤ 1
```

Then evidence can be thought of as:

```text
α = α₀ + Σ w_i · success_i
β = β₀ + Σ w_i · failure_i
posterior_mean = α / (α + β)
```

Where:

- `α₀` and `β₀` are prior/pseudocount mass;
- `success_i` is 1 for useful success evidence and 0 otherwise;
- `failure_i` is 1 for useful failure evidence and 0 otherwise;
- `λ` controls how quickly older evidence fades.

This formula is a **mental model**, not an instruction to hand-tune internal constants. The operational takeaway is:

1. recent outcomes matter more;
2. more evidence reduces overreaction;
3. failure evidence should propagate back into future routing;
4. routing confidence is advisory evidence, not permission to bypass immutable guards.

## Hard guards versus soft probability

Not all decisions are probabilistic. This distinction is essential.

### Immutable hard guards

Hard guards are conditions that must not be overridden merely because a probability estimate looks favorable. They include:

- `requires_write=true`
- `forced_split=true`
- explicit `--risk medium` or `--risk high`

The exact implementation can combine these with other policy inputs, but conceptually they say: **this class of work is not eligible for casual treatment**.

A write operation changes persistent state. A forced split is an explicit operator or policy demand for isolation. Medium/high risk means the cost of being wrong is too large for a lightweight path.

### Soft probability routing

Soft routing applies where the system has discretion. Evidence, EWMA/Beta-style confidence, project context, task kind, and optional API evaluation can influence the route.

Soft signals are useful for efficiency, but they are not a license to weaken:

- write isolation;
- merge gates;
- verification independence;
- checkpoint safety;
- strict-dispatch input requirements.

### Optional Decision API: `off`, `shadow`, `on`

`DECISION_API` controls the optional external evaluation path:

| Mode | Meaning | Appropriate use |
|---|---|---|
| `off` | No API participation. | Default conservative posture, or no key/endpoint available. |
| `shadow` | API evaluation is observed as a signal without becoming the authority. | Calibration, comparison, and rollout analysis. |
| `on` | API evaluation may participate in routing. | Only after operators understand latency, failure behavior, and policy interaction. |

If no credential is present, the integration is forced off. Even when enabled, API evaluation is a soft signal. It does not erase hard guards.

## The verification loop

Orchestration without feedback becomes expensive ritual. dgate's feedback loop is built around `dg record`, verdict files, and `dg backprop`.

```text
worker produces implementation
        ↓
independent verifier inspects exact head
        ↓
verdict JSON: pass / rework / fail + evidence
        ↓
dg backprop records outcome and ownership closure
        ↓
future routing reflects what happened
```

### Why verification is fail-closed

Exit 3 is deliberate. It means the system refused to treat uncertain or invalid evidence as success. Important fail-closed cases include:

- verdict says `rework` or `fail`;
- verified head does not match expected head;
- verifier and producer are from the same model family;
- pipeline escalation occurs.

The key idea: **absence of proof is not proof of absence**. A missing verdict, stale head, or non-independent verifier cannot be laundered into confidence by optimistic wording.

### Why model-family independence matters

A verifier that shares the producer's model family may share the same blind spots, training habits, or failure modes. Cross-model-family verification is imperfect, but it reduces correlated error. That is why same-model-family evidence is rejected for protected independent verification rather than merely annotated.

## Ownership and roles

dgate's role model is operational, not theatrical:

| Role | Mental job |
|---|---|
| `lead` | Owns scope, decomposition, integration, and final accountability. |
| `sublead` | Owns a bounded parallel slice, usually with explicit owner scope. |
| `explore` | Reads, maps, and proposes without becoming the writer by default. |
| `coder` | Implements bounded work in an isolated context. |
| `verifier` | Independently checks evidence and produces verdicts. |
| `advisor` | Gives targeted review or specialist judgment without owning integration. |

Canonical role spelling matters because role data appears in guard logic, worker dashboards, merge protection, reaping, and pipeline behavior. A mistyped role is not a harmless label; it can misfile ownership or bypass the intended operational mental model.

## Execution supervision

`dg wrap` is a process supervisor rather than a simple shell prefix. It exists because long-running AI workers fail in more ways than ordinary commands:

- they can go silent while still doing useful CPU work;
- they can freeze on terminal input or workspace trust prompts;
- they can hit rate limits after partial progress;
- they can produce token/cost telemetry that matters operationally;
- they can leave orphaned terminals, processes, or worktrees.

The wrapper therefore tracks lifecycle metadata, stall windows, retry policy, usage source, expected fork/generation/attempt ownership, and child exit passthrough.

A useful mental distinction:

- **child exit code** answers “did the worker command itself succeed?”
- **wrapper metadata** answers “was it owned, supervised, retried, timed out, or attributed correctly?”

Both matter.

## Checkpoint-gated deletion

Deleting a worktree is a destructive operation. The correct question is not “can git delete it?” but “have we preserved enough verified state to recover what matters?”

dgate therefore uses SHA-256 checkpoint verification before removal:

```text
checkpoint create
        ↓
checkpoint verify
        ↓
worktree remove allowed
```

`dg worktree remove --force` does **not** mean “force past checkpoint safety.” It only passes force semantics to the underlying git removal after dgate's gate is satisfied. The checkpoint gate itself exits 4 when deletion must be refused.

This is a good example of the broader architecture: convenience flags may affect the backend operation, but they do not silently weaken a safety invariant.

## Durable state: SQLite WAL as the single source of truth

The Rust v2 system uses `dgate-core` with a SQLite database in write-ahead logging (WAL) mode as the operational single source of truth (SSOT). In practical terms:

- events and records survive process restarts;
- dashboards read rather than invent state;
- multiple surfaces can observe the same operational truth;
- cleanup/reconciliation can compare filesystem, terminal, and recorded ownership state.

WAL mode is important because readers and writers can coexist more effectively than in a naive single-file database model. The architectural point is not the SQLite feature name; it is that operational evidence must be durable and queryable.

### Database location discipline

The database path is resolved by explicit precedence:

```text
--db
→ DGATE_DB_PATH
→ legacy database aliases
→ XDG state location
→ default user state location
```

This means scripts should prefer explicit `--db` when correctness depends on which database is being read. Otherwise, two terminals can appear to disagree simply because they are looking at different files.

## Rust v2 binary surfaces

The v2 architecture is a single Rust system with multiple operator surfaces. The retired Node v1 implementation is fully out of scope; do not use old Node-era assumptions, file layouts, or commands when reasoning about current behavior.

### `dgate-core`

The core owns durable state, routing/verification logic, checkpoint logic, roster/pricing/usage handling, hooks, live synchronization, merge protection, and other shared behavior.

Think of it as the control plane's memory and rule engine.

### `dgate-cli` / `dg`

`dg` is the primary operator and automation surface. It exposes the command groups documented in [CLI Reference](../reference/cli-reference.md):

1. routing and probability gate;
2. dispatch and execution;
3. pipeline and merge;
4. verification and backpropagation;
5. checkpoints and cleanup;
6. monitoring, analytics, and footprint;
7. setup and hooks.

Because it is scriptable, its exit codes and parser quirks matter. In particular, non-`wrap` fatal errors may currently print fallback output and exit 0, so automation must inspect stderr/JSON rather than relying only on status.

### `dgate-tui`

The TUI is a read-only operational terminal interface. It is designed for humans watching live state. It uses read-only database access and supports a snapshot/demo mode for non-TTY capture.

It does not define truth independently; it renders the shared state.

### `dgate-gui`

The GUI is a desktop-oriented live surface. It provides visual focus, detail inspection, pause/refresh controls, and controlled worker interruption through hc. Unlike CLI paths, the GUI currently hardcodes the `hc` executable name.

The GUI is an operator surface, not a separate orchestration brain.

### `dg serve`

`dg serve` exposes a loopback web dashboard and JSON/SSE routes. It also supports optional Cloudflare Access protection and auto-wake behavior.

Its only write-oriented web path is the TODO-location update surface; most routes are read-oriented snapshots, task data, footprint data, lead screen/notify surfaces, or control endpoints guarded for local JSON semantics.

## Event flow end to end

A risky implementation usually moves through this sequence:

```text
brief with Standards/Spec/Merge Danger
        ↓
strict dispatch validates plan and capacity
        ↓
fork + worktree ownership established
        ↓
worker execution under wrap/pipeline
        ↓
records and telemetry written to SQLite
        ↓
independent verifier checks exact head
        ↓
backprop consumes verdict and closes ownership
        ↓
merge train or integration proceeds only within gates
        ↓
checkpointed cleanup removes obsolete state safely
```

A simple read-only operation should not need all of that. The architecture's value is proportional enforcement: heavy machinery appears when risk justifies it and stays out of the way when it does not.

## Failure philosophy

The design repeatedly chooses **fail-closed for safety** and **fail-open only where control flow must not be corrupted**.

### Fail-closed examples

- strict dispatch blocks invalid or missing briefs with exit 2;
- invalid verification or escalation exits 3;
- unverified checkpointed deletion exits 4;
- same-model-family independent verification is rejected;
- merge-train sublead actions are blocked.

### Deliberate fail-open example

`dg hook` always exits 0 and can emit `{}`. Hooks sit inside another agent's tool-control path. If telemetry collection breaks, silently corrupting every host tool decision would be worse. The cost is that hook exit 0 is not proof of collection; audit with database-backed stats when needed.

### Current fatal-fallback caveat

Most non-`wrap` fatal errors are converted into fallback output and exit 0. This is a known v2 quirk, not a desired mental model. Operators should treat `[dg] db fallback:` as failure evidence. See [Exit Codes](../reference/exit-codes.md).

## The right mental questions

When deciding what dgate is doing, ask these in order:

1. **Is this operation risky, persistent, or write-capable?** If yes, hard guards dominate convenience.
2. **Who owns the fork/worktree?** Unowned parallelism becomes orphan state quickly.
3. **What exact head was verified?** Verification of the wrong commit is not verification of the current one.
4. **Is the verifier independent?** Shared model family means correlated blind spots.
5. **Did backprop close the loop?** A pass that is not recorded does not teach the system or close ownership.
6. **Which surface am I looking at?** CLI, TUI, GUI, and web dashboard are views/controllers over shared state, not separate truths.
7. **Am I trusting exit code alone?** In v2, inspect fallback stderr and JSON success fields too.

## What not to do

- Do not use probability routing to argue around explicit write/risk guards.
- Do not treat `--force` on worktree removal as a checkpoint bypass; it is not one.
- Do not treat hook exit 0 as proof that telemetry was written.
- Do not treat a stale binary as authoritative after repository updates.
- Do not resurrect Node v1 assumptions; the current architecture is Rust v2.
- Do not edit engine-owned pipeline or checkpoint state as a first-line repair. Diagnose through commands and preserve evidence.

## One-sentence mental model

**dgate is a Rust v2 risk-priced control plane that keeps simple work cheap, forces risky work into isolated and independently verified paths, records the outcome in a durable SQLite SSOT, and feeds that outcome back into future routing decisions.**
