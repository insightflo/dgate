<p align="right">
  <strong>English</strong> · <a href="README.ko.md">한국어</a>
</p>

<p align="center">
  <img src="./assets/readme/hero.png" width="100%" alt="dgate — Empirical Multi-Agent Orchestrator with 0-turn sharp routing and 0-token Sublead pipeline">
</p>

<div align="center">

<p>
  <img src="https://img.shields.io/badge/dependencies-0_npm-2ea043?style=flat-square" alt="0 npm dependencies">
  <a href="#rust-v2-workspace--optional-gpui-app"><img src="https://img.shields.io/badge/Rust_v2_+_GPUI-~3.7ms_startup-dea584?style=flat-square" alt="Rust v2 ~3.7ms startup"></a>
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-0078d4?style=flat-square" alt="macOS Linux Windows">
  <a href="#verification"><img src="https://img.shields.io/badge/tests-576_total-2ea043?style=flat-square" alt="576 tests passing"></a>
  <img src="https://img.shields.io/badge/node-%3E%3D22.6-339933?style=flat-square" alt="Node 22.6+">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-111827?style=flat-square" alt="MIT License"></a>
</p>

<p>
  <a href="#live-control-surfaces">Live Control</a> ·
  <a href="#prerequisites--what-requires-herdr-hc">Prerequisites</a> ·
  <a href="#30-second-quick-start">Quick Start</a> ·
  <a href="#architecture">Architecture</a> ·
  <a href="#zero-token-sublead-pipeline--cli">0-Token Pipeline &amp; CLI</a> ·
  <a href="#hot-swappable-roster">Roster</a> ·
  <a href="#security--isolation">Security</a> ·
  <a href="#rust-v2-workspace--optional-gpui-app">Rust v2 &amp; GPUI</a>
</p>

Bind any local CLI coding agents (`claude` · `codex` · `devin` · `pi` · `gemini` · `agy` · `custom`) across five role slots (`lead` · `explore` · `coder` · `verifier` · `advisor`). Tasks proven stable in local SQLite telemetry go straight to a readonly worker with **0 Lead LLM turns**, while a deterministic **0-token state machine** drives isolated `git worktree` pipelines. When subscriptions or quotas shift, swap one `roster.json`.

<!-- gitreels:start -->
<p align="center">
  <a href="https://gitreels.com/insightflo/dgate"><img src="https://gitreels.com/insightflo/dgate.webp" alt="insightflo/dgate in 15 seconds" width="100%"></a>
  <br>
  <a href="https://gitreels.com"><img src="https://gitreels.com/badge.svg" alt="Made with GitReels" height="24"></a>
</p>
<!-- gitreels:end -->

</div>

---

## Live Control Surfaces

`dgate` ships three native, read-only-first observation planes sharing one local SQLite SSOT (`~/.local/state/dgate/decision.db`): a **dual-view localhost SSE web dashboard** (`dg serve`, with persisted KLIC Dark/Light theme toggle, header Decision Gate ON/OFF switch, and Decision API Settings modal), a **Rust ratatui TUI** (`dgate-tui`), and an **optional GPUI desktop app** (`dgate-gui`). All screenshots below are captured directly from the real UI with sanitized repository telemetry.

### 1. Signal Topology (Dark Mode) — `dg serve`

Real-time graph mapping Lead, Sublead clusters (`↳ sublead-*`), parallel worktree coders, readonly explorer, independent verifier, and on-demand advisor alongside EWMA Beta Decision Gate bars (`θ_sharp = 0.70`), per-repo Markdown TODOs, and a persistent Inspector + Lead Console.

<p align="center">
  <img src="./assets/readme/screen-topology-dark.png" width="100%" alt="dg serve Dark Signal Topology view showing TODO panel, Decision Gate probability bars, 4 active worker nodes, Local Status inspector, and Lead Console">
</p>

### 2. Factory Pipeline View (Light Mode) — `dg serve`

Switch top-center from Topology to **Factory** for a single-pass 5-stage runtime pipeline (`Local Triggers → Dispatch / Coder / Verifier / Advisor / Backprop → Local Results`) where active stages illuminate automatically, paired with the live OS/herdr process mapping inspector.

<p align="center">
  <img src="./assets/readme/screen-factory-light.png" width="100%" alt="dg serve Light Factory Pipeline view showing 5-stage runtime pipeline, active Coder and Verifier counters, TODO checklist, and Live Mapped Processes inspector">
</p>

### 3. Inspector Detail Views — Lead Console & Filesystem Footprint

- **Routing Detail, Audit Log & Interactive Lead Console**: Inspect any node's routing probability and `decision_events` audit stream while steering the selected repository's Lead directly (`hc read` / `hc send`, file/image attachments, slash commands, quick-prompt chips).

<p align="center">
  <img src="./assets/readme/screen-detail-console.png" width="100%" alt="dg serve Detail & Logs inspector with expanded Lead Console displaying role-colored orchestration output and verdict summary">
</p>

- **Filesystem Footprint & Worker Scope Audit (`발자국` / `dg footprint scan`)**: Track 15-minute host disk/RAM deltas, newly created artifacts, SQLite DB accumulation, and per-worker out-of-scope file modifications (`밖 1` alert) in real time.

<p align="center">
  <img src="./assets/readme/screen-detail-footprint.png" width="100%" alt="dg serve Filesystem Footprint inspector showing host disk and RAM meters, 15-minute file growth, DB count, and out-of-scope worker change alerts">
</p>

### 4. Native Rust Terminal Dashboard — `dgate-tui`

Zero-dependency ratatui TUI (`~3.7ms` native startup) with hot-reloading `roster.json`, Decision Gate threshold markers, Sublead cluster ownership, horizontal overflow panning (`←`/`→`), and read-only DB/process polling.

<p align="center">
  <img src="./assets/readme/screen-tui.png" width="100%" alt="dgate-tui native Rust ratatui terminal dashboard displaying Advisor, Lead, Verifier, Decision Gate bars, 4 worker cards, and decision_events logs">
</p>

<details>
<summary><b>Control Surface Commands &amp; TUI Keybindings</b></summary>

```bash
dgate-tui                                        # Native ratatui TUI (current repo; --all for all repos)
dgate-tui --demo                                 # Render built-in demo snapshot (no DB or hc needed)
dgate-tui --snapshot                             # Print static frame to stdout and exit
dg serve --port 4747 --scope-tabs 0              # Localhost SSE web dashboard (KLIC Dark/Light theme, Topology & Factory views, Settings modal)
dg serve --port 4747 --auto-wake                 # Auto-wake live Leads when 0 sub-agents run: missing TODO (60s), idle Lead (TODO≥1, 60s), or solo Lead (TODO≥2, 180s)
dg explore "map auth middleware and test files"  # 1-line delegation to low-cost read-only explore worker (--bg for parallel hc run)
dg serve --port 4747 --public-origin https://dg.example.com \
  --cf-access-team my-team --cf-access-aud <aud> --cf-access-email <allowed-email>  # Reverse proxy + Cloudflare Access RS256 JWT guard
dg footprint scan                                # Filesystem footprint & worker scope audit (dg footprint show)
dg todo-location --repo <dir> -- "docs/roadmap.md"  # Register TODO path → picked up by web TODO pane (non-standard *todo*/*tasks*.md files also auto-register on PostToolUse)
npm run ui-gate                                  # Automated headless Chromium UI/contrast/a11y/security gate (16 checks)
npm run dgate-gui                                # Optional GPUI 0.2.2 GPU-accelerated desktop app
```

| Key | Action |
| :--- | :--- |
| `q` / `Q` / `ㅂ` / `Ctrl+C` | Quit |
| `a` / `A` | Toggle all-repos vs current-repo scope |
| `r` / `R` | Force refresh |
| `←` / `→` | Move selected worker card left/right (horizontal overflow pan) |
| `Tab` / `Shift+Tab` | Cycle focus / view tabs forward and backward |
| `1`–`4` | Jump directly to compact view tabs 1–4 |

</details>

---

## Why dgate

- **Empirical Decision Gate (0 Lead Turns on `sharp`)** — Computes EWMA Beta posteriors over local SQLite(WAL) telemetry to route proven low-risk tasks directly to a readonly worker (`sharp`) and escalate writes, high-risk tasks, or 2 consecutive errors (`forced split`) to the Lead.
- **0-Token Sublead Pipeline & Readonly Pre-Scouting** — Automatically runs non-overlapping tasks in parallel isolated `git worktree`s. When a brief lacks `file:line` anchors, a lightweight readonly `explore` worker writes `.herdr/context/<fork_id>-map.md` first, while `dg pipeline run` drives `explore → coder → verifier → rework/g3 → READY_PR` with **zero persistent sublead LLM tokens**.
- **Independent Cross-Model Verification & Physical Guardrails** — Fail-closed readonly hooks (`dg hook --guard`), worktree caps & write-root whitelists (`.herdr/limits.json`), SHA-256 worktree checkpoints before deletion (`exit 4` gate), and structured verdict backpropagation (`dg backprop`).
- **Single Rust v2 Workspace, 0 npm Dependencies** — `~3.7ms` native startup across macOS, Linux, and Windows (3-OS GitHub Actions CI). One `npm run install:global` exposes `dg`, `dgate`, `dgate-tui`, and `dgate-gui` in any repository.

---

## Prerequisites & What Requires `herdr` (`hc`)

`dgate` separates **local decision/observation** from **background worker session control**. Check what you need for your adoption level:

| Component | Status | What It Unlocks |
| :--- | :--- | :--- |
| **Rust toolchain (`cargo` stable)** + **`git`** | **Required** | Builds every binary (`dg` · `dgate` · `dgate-tui` · `dgate-gui`) and enables git worktrees & SHA-256 checkpoints. |
| **Local Coding CLI (1+)** (`claude` · `codex` · `devin` · `pi` · `gemini` · `agy` · `custom`) | **Required for AI execution** | Actual worker roles (`lead` · `explore` · `coder` · `verifier` · `advisor`). Without any CLI, `--dry-run`, `dg route`, `dg stats`, and `--demo` still run standalone. |
| **`herdr` (`hc` CLI / `herdr-app`)** | **Required for full orchestration & Lead Console** | Spawning/controlling background parallel workers (`hc run --bg -- dg wrap ...`), `dg pipeline run`, `dg send` / `dg reconcile` / `dg reap`, Sublead cluster tracking, and the interactive **Lead Console** in `dg serve` (`hc read` / `hc send`, `hc put` file/image attachments, and notification badges). |
| **Node.js 22.6+** | **Optional** | Convenience `npm run` scripts and `npm run install:global` wrapper installer (0 external npm packages). |
| **`fswatch`** / **`GEMINI_DECISION_API_KEY`** | **Optional** | `fswatch` adds live filesystem watching to `dg footprint`; API key enables optional `shadow`/`on` probability calibration (default `DECISION_API=off`, 100% free local SQLite stats). |

> [!IMPORTANT]
> **Can I use `dgate` without `herdr` (`hc`)?**  
> **Yes, for standalone monitoring, routing, and wrapping:** `dg route` · `dg gate` · `dg wrap` · `dg stats` · `dg report` · `dg checkpoint` · `dg hook --guard` · `dgate-tui` · `dg serve` (OS `ps` process detection, local git/worktrees, TODO panel, and filesystem footprint) all work with **zero `hc` dependency**.  
> **No, for full automated multi-worker dispatch & live Lead steering:** launching parallel background workers (`dg dispatch` live / `dg pipeline run`) and steering leads from the web Lead Console require **`hc` (`herdr`)** on `PATH` (or via `HC_BIN`). Run `npm run setup:check` anytime to inspect which tools are detected.

---

## 30-Second Quick Start

Node.js is **optional**; the shipped product is a Rust workspace. Pick the path that matches how you want to invoke the binaries.

### Path A: Pure Rust (Zero Node.js)

```bash
git clone https://github.com/insightflo/dgate.git && cd dgate
cargo build --release --workspace       # builds dg · dgate · dgate-tui · dgate-gui
./target/release/dg setup --check       # read-only environment diagnosis
./target/release/dg serve --port 4747   # web dashboard — or run ./target/release/dgate-tui
```

Plain `cargo build --release` builds only the default workspace members (`dgate-core` + the `dg`/`dgate` CLI). Use `--workspace` when you want the TUI and GUI binaries too.

### Path B: Global Wrappers (Node.js >= 22.6)

```bash
git clone https://github.com/insightflo/dgate.git && cd dgate
npm run build            # cargo build --release --workspace
npm run install:global   # installs dg · dgate · dgate-tui · dgate-gui wrappers in ~/.local/bin
dg setup --check         # read-only check of Rust, coding CLIs, hc (herdr), and roster
dg serve --port 4747     # launch localhost SSE web dashboard — or run dgate-tui / dgate-gui
```

> [!WARNING]
> The `~/.local/bin/*` wrappers are **path-bound to this clone**; they exec `target/release` or `target/debug` inside the repository rather than copying binaries. Re-run `npm run build` after `git pull` or `cargo clean`, and re-run `npm run install:global` if you move the repository.

> [!TIP]
> **Non-invasive 3-module adoption**: adopt only what you need. Modules 1–2 modify **zero** target-repository files:
> 1. **Monitor only** (`dgate-tui` · `dg serve` · `dgate-gui`) — zero repo edits; works even without `hc` through OS `ps` + SQLite observation.
> 2. **Router only** (`dg route` · `dg stats` · `dg suggest-session`) — pure local SQLite telemetry; no `hc` needed.
> 3. **Full orchestrator** (`dg dispatch` · `dg pipeline` · `dg merge-train`) — requires `hc` + at least one coding CLI.
>
> Repo guard installation is explicit opt-in: run `dg setup --repo <dir>` to install or refresh `.agents/hooks.json` and the managed `AGENTS.md` contract block (plus local git exclude metadata). It is never required for Monitor-only or Router-only use.

<details>
<summary><b>Standalone 3-Line Rehearsal (No <code>hc</code>, External CLIs, or API Keys)</b></summary>

```bash
./target/release/dg route --task-kind explore_read                                  # sharp/split decision (0 LLM turns)
./target/release/dg wrap --route tool_select --tool-class shell_exec -- echo hi     # watchdog-wrapped telemetry run
./target/release/dg stats --cost --timing && ./target/release/dg report             # cost/timing stats & rule candidates
./target/release/dg dispatch --task-kind multi_edit --repo . --dry-run              # safe orchestration rehearsal (:memory: DB)
```

- **Agent Skill Integration**: [skills/dgate/SKILL.md](skills/dgate/SKILL.md)

</details>

---

## Architecture

<p align="center">
  <img src="./assets/readme/architecture-en.svg" width="100%" alt="dgate Pre-Lead Decision Gate (Layer 0) and 5-Layer Orchestration Architecture">
</p>

| Layer | Responsibility | Key Contract |
| :--- | :--- | :--- |
| **Layer 0 · Pre-Lead Gate** | `dg route` / `dg dispatch` (0 LLM turns) | EWMA Beta posterior across 7 task kinds (`explore_read`, `code_search`, `single_edit`, etc.) → `sharp` or `split` |
| **Layer 1 · Lead** | Planning, worker briefs, serial merge | Records stats (`HERDR_DB_WRITE=1`), enforces `merge_danger` & `--after` gates |
| **Layer 2 · Swarm / Pipeline** | Readonly explore + parallel `git worktree` coding | Parallel by default for disjoint scopes; intra-wave transitions run via `dg pipeline run` (0 tokens) |
| **Layer 3 · Independent Verifier** | Cross-model, readonly verification | `.herdr/verify/<fork_id>-verdict.json` SSOT → `dg backprop` fail-closed |
| **Layer 4 · On-Demand Advisor** | 3 gates: Plan (G1), 2× Error (G2), Pre-Merge (G3) | Single verdict marker response, then immediate `hc kill; hc rm` cleanup |

> [!NOTE]
> **Role Separation & Worker Execution Contract**  
> Decision routing, gates, and `dg wrap` telemetry (`~/.local/state/dgate/decision.db`) work standalone without `hc`. Background session lifecycle (`hc run/wait/send/kill`) and live steering run on top of `hc`. All external workers launch via `hc run --bg -- dg wrap ...` (no unwrapped `nohup`/`disown`). Long autonomous runs follow [docs/autonomous-run-contract.md](docs/autonomous-run-contract.md).

---

## Zero-Token Sublead Pipeline & CLI

<p align="center">
  <img src="./assets/readme/pipeline-en.svg" width="100%" alt="dgate Zero-Token Sublead Pipeline State Machine driving explore, coder, verifier, and rework/G3 to READY_PR or exit 3 escalation">
</p>

Run `dgate` against any local repository via `--repo` (full multi-PR playbook in [docs/WORKFLOW.md](docs/WORKFLOW.md)):

```bash
dg dispatch --task-kind multi_edit --repo /path/to/your-project --dry-run
```

- **`dg pipeline init|step|status|run`** — Deterministic **0-token state machine** eliminating ~70% mechanical sublead transition token waste ([docs/sublead-pipeline-design.md](docs/sublead-pipeline-design.md)). Drives `explore → coder → verifier (cross-model enforced) → rework/g3 → READY_PR` from `.herdr/pipelines/<fork_id>.json`, exiting `3` only on budget exhaustion, `verdict=human`, or protocol violations for a 1–2 turn escalation.
- **`dg suggest-sublead`** — Evaluates 3-axis signals from `decision.db` or pre-flight `--scopes <p1,p2,...>` with 0 LLM calls to recommend parallel worktree partitioning ([docs/sublead-design.md](docs/sublead-design.md)).
- **`dg suggest-session`** — Decides **ephemeral (1-task)** vs. **warm reuse (prompt cache)** for coders with 0 LLM calls (`verifier`/`advisor` are always ephemeral; auto-resets on 2× consecutive failure, compaction, 5 tasks / 35 turns, or <70% first-pass rate).
- **`dg merge-train`** — Serializes `READY_PR` merges under strict branch protection with CI re-check and sublead merge-blocking guards.
- **Task Authoring Companions (Optional, Stage-Based)** — Use [sdd-tool](https://github.com/JakeB-5/sdd-tool) (`sdd init` → `/sdd-spec` · `/sdd-tasks`, `.sdd/`) when starting greenfield projects or initial feature specs, and [todo-flow](https://github.com/JakeB-5/todo-flow) (`.todo-flow/`) for follow-up tracks once code matures; `dgate` auto-detects both checklists in TUI/GUI/Web dashboards and recommends them contextually in `dg setup --check`.
- **Dispatcher & TODO Gates** — `--brief-file <path>` mechanically validates `## Standards` / `## Spec` / `## Merge Danger`, `door: one-way|two-way`, and `blast_radius` (≤500 chars, ≤64KB UTF-8; template: [docs/verifier-brief-template.md](docs/verifier-brief-template.md)); `--after <fork_id>` defers dispatch until predecessor forks close; and the **Pre-Dispatch TODO Gate** never blocks worker dispatch—when a repo has no checklist TODO file, `dg dispatch` injects `[dgate TODO 작성 요청]` into the Lead prompt (plus `todoGate` metadata), `dg serve` can nudge live Leads on `missing_todo` (auto-wake or manual button), and `dg hook --collect` auto-registers newly written non-standard `*todo*`/`*tasks*.md` files into `.herdr/todo-path`.

<details>
<summary><b>Complete <code>dg</code> Subcommand Reference (30 commands)</b></summary>

| Command | Purpose |
| :--- | :--- |
| `route` | Evaluate `sharp`/`split` routing with 0 LLM turns; supports dynamic cost-aware `θ_sharp` via `--roster`/`--profile` |
| `gate` | Evaluate entry posterior, hard guards, and forced-split escalation for one route/tool-class pair |
| `close` | Close a fork as `ok`, `fail`, or `rerouted` |
| `touch` | Refresh a fork heartbeat TTL |
| `record` | Record one manual EWMA telemetry sample with optional token/cost metadata |
| `backprop` | Apply verifier `[FAIL]` or a structured `--verdict-file` verdict back to the source fork, fail-closed |
| `attempt` | Query or bump fork `generation`/`attempt` fencing (`--bump-gen`) |
| `retro` | Generate a redacted failure retrospective for the next worker brief |
| `reconcile` | Reconcile finished `hc` terminals with open forks by exit code |
| `settle-orphans` | Reconcile, then settle TTL-expired orphan forks (`--no-hc` optional) |
| `todo-location` | Register, show, or clear `<repo>/.herdr/todo-path` for the web TODO panel (non-standard checklist `*todo*`/`*tasks*.md` files also auto-register via `dg hook --collect`) |
| `wrap` | Wrap a worker command with stall watchdogs, artifact contracts, usage/cost capture, retry, and atomic SSOT commit |
| `compact` | Compact the SQLite decision DB and roll up old events/stats |
| `stats` | Read cost and deduplicated execution/wait timing (`--cost`, `--timing`, `--days`) |
| `checkpoint` | `create`/`verify`/`restore` git-native worktree snapshots with SHA-256 manifests |
| `worktree` | `worktree remove` physically blocks deletion until checkpoint verification passes (`exit 4`) |
| `report` | Produce a read-only rule-candidate report; never mutates prompts, code, or DB |
| `hook` | `--guard` fail-closed readonly/resource guard or `--collect` fail-open telemetry + automatic non-standard TODO path registration |
| `setup` | Inspect environment, generate roster interactively, and opt-in install repo hooks/contracts (`--check`, `--json`, `--yes`, `--force`, `--repo`) |
| `dispatch` | Issue a dispatch fork and worker command with `--brief-file`, `--after`, roster, worktree-cap, and non-blocking pre-dispatch TODO request injection |
| `dispatch-mode` | Read or set `off`/`strict` dispatch enforcement for `delegate_swarm` wraps |
| `explore` | Delegate a read-only investigation to the low-cost `explore` slot (`--bg` uses `hc run --bg`) |
| `send` | Send a verified `hc` message with retry (`--attempts`), exiting nonzero when delivery is unconfirmed |
| `reap` | Reap idle finished `hc` terminals (`--minutes`, `--role`, `--owner`, `--dry-run`) |
| `suggest-sublead` | Recommend parallel worktree partitioning and sublead count with 0 LLM calls |
| `suggest-session` | Decide ephemeral vs warm-reuse session lifecycle with 0 LLM calls |
| `pipeline` | `init`/`step`/`status`/`run` deterministic 0-token sublead state machine |
| `merge-train` | Serialize ready-PR merges with CI re-checks and sublead merge blocking |
| `footprint` | `scan`/`show` filesystem growth, DB accumulation, and worker out-of-scope writes |
| `serve` | Run the localhost SSE web dashboard with KLIC Dark/Light themes, header Decision Gate switch, persisted Settings modal, Cloudflare Access, and `missing_todo`/idle/solo auto-wake controls |

</details>

---

## Hot-Swappable Roster

All role-to-model bindings live outside the binary. Swap one JSON file whenever quotas or providers change:

```text
--roster <path>  >  HERDR_ROSTER_PATH  >  <repo>/.herdr/roster.json  >  ~/.config/herdr-quad/roster.json  >  built-in (quota-saver)
```

Start with **`dg setup`** rather than hand-copying blindly. In a terminal it runs an interactive CLI auto-detection wizard and can write a tailored `roster.json`; `dg setup --check` and non-TTY runs are read-only. Safe automation modes are explicit:

- `dg setup --yes` accepts the recommended safe path but **preserves a valid existing `roster.json`**.
- `dg setup --yes --force` intentionally overwrites even a valid existing roster with the detected recommendation.
- The global config directory is named `~/.config/herdr-quad/` for historical v1 compatibility. `dgate` v2 keeps that namespace so existing user configuration continues to load; it is not a separate product database.

The following starter profile is copy-paste-valid JSON and mirrors the concrete schema used by [`.herdr/roster.example.json`](.herdr/roster.example.json). It omits model names where the CLI default is desired instead of using placeholder text:

```json
{
  "defaultProfile": "quota-saver",
  "profiles": {
    "quota-saver": {
      "dailyTurnBudgets": { "agy": 0 },
      "roles": {
        "lead": { "cli": "pi", "thinking": "max" },
        "explore": { "cli": "pi", "thinking": "medium", "readonly": true },
        "coder": { "cli": "devin", "permissionMode": "auto" },
        "verifier": { "cli": "pi", "thinking": "max", "readonly": true },
        "advisor": { "cli": "pi", "thinking": "high", "readonly": true, "onDemand": true, "quotaBucket": "pi" }
      }
    }
  }
}
```

| Built-in Profile | Role Binding | Behavior |
| :--- | :--- | :--- |
| `quota-saver` *(default)* | `lead`, `verifier`, `advisor` on `pi` (advisor on-demand) | Zero `agy` consumption in both always-on and on-demand roles |
| `agy-quad` *(opt-in)* | `lead`, `verifier`, `advisor` on `agy` | Auto-demotes to `quota-saver` when the daily turn budget is reached |

- Partial overrides inherit built-in defaults; `"cli": "custom"` binds any local terminal CLI (`codex`, `opencode`, `aider`, etc.).
- Optional `pricing.relativeCost` enables cost-aware dynamic `θ_sharp = clamp((C_eff(explore)+C_switch)/(C_eff(lead)+C_switch), 0.70, 0.90)`.

<details>
<summary><b>Environment Variables Reference (categorized)</b></summary>

The exhaustive per-variable manual is [docs/reference/environment-variables.md](docs/reference/environment-variables.md).

### Database

| Variable | Purpose |
| :--- | :--- |
| `DGATE_DB_PATH` | Primary SQLite decision DB override (default `~/.local/state/dgate/decision.db`; explicit `--db` wins over all env vars) |
| `DECISION_ORCHESTRATOR_DB_PATH` | Legacy DB-path alias retained for v1 compatibility |
| `GEMINI_TRICK_DB_PATH` | Older legacy DB-path alias retained for v1 compatibility |

### Decision API

| Variable | Purpose |
| :--- | :--- |
| `DECISION_API` | `off` (default, zero network) · `shadow` (parallel evaluation only) · `on` (cold-start `basis:prior` application behind hard guards) |
| `GEMINI_DECISION_API_KEY` | Primary Google Decision API key sent only in the `x-goog-api-key` header; if both primary and fallback keys are missing/blank, forces `DECISION_API=off` |
| `DECISION_API_BASE_URL` | Primary endpoint override (default `https://generativelanguage.googleapis.com`) |
| `DECISION_API_MODEL` | Primary model override (default `gemini-decision-2`) |
| `DECISION_API_TIMEOUT_MS` | Primary request timeout in ms (default `3000`, clamped to `50–30000`) |
| `TYPESAFE_API_KEY` | Optional TypeSafe Jev fallback key (`JEV_API_KEY` alias), sent only in `Authorization: Bearer`; automatically activates if `gemini-decision-2` fails (or standalone when primary key is unset) |
| `DECISION_API_FALLBACK_BASE_URL` | Fallback endpoint override (default `https://api.typesafe.ai/v1/systemone`) |
| `DECISION_API_FALLBACK_MODEL` | Fallback model override (default `jev-latest`) |
| `DECISION_API_FALLBACK_TIMEOUT_MS` | Fallback request timeout in ms (defaults to `DECISION_API_TIMEOUT_MS`, clamped to `50–30000`) |

> Local dashboard overrides: the `dg serve` header Decision Gate switch and Settings modal persist non-secret options to `decision-api.json` and write-only API keys to `secrets.env` (`chmod 600`); explicit environment variables still take precedence when set.

### Guard & Role

| Variable | Purpose |
| :--- | :--- |
| `HERDR_ROLE` | Role identity (`lead`, `sublead`, `verifier`, etc.) used by guard and lifecycle rules |
| `HERDR_READONLY` | `1` enables fail-closed readonly guard behavior |
| `HERDR_DELEGATE_MODE` | `hc` forbids built-in subagent delegation tools so workers are spawned only through `hc` |
| `HERDR_MERGE_GATE` | `1` blocks merge/publish commands until a fresh advisor pass exists |
| `HERDR_DB_WRITE` | `1` allows PostToolUse telemetry writes; unset means collect stays inert |
| `HERDR_CONVERSATION` | Conversation ownership scope used by wrap/verdict accounting |
| `HERDR_FORK_ID` | Fork ownership scope propagated to workers and verdict validation |
| `HERDR_ROSTER_PATH` | Override the roster lookup path after an explicit `--roster` flag |

### Wrap & Caps

| Variable | Purpose |
| :--- | :--- |
| `DGATE_MAX_WORKTREES` | Worktree cap override (default `5`, or per-repo `.herdr/limits.json`) |
| `DGATE_MAX_SUBLEADS` | Sublead cap used by dispatch and `suggest-sublead` |
| `DGATE_STALL_MS` | Default wrap stall window in ms (default `300000`) |
| `DGATE_STALL_ACTION` | Default stall action: `kill` or `warn` (default `kill`) |
| `DGATE_WRAP_RETRY` | Default transient-failure retry count (default `1`, valid range `0–5`) |
| `DGATE_PRICING_FILE` | Pricing table path (default `~/.config/herdr-quad/pricing.json`) |
| `DGATE_EXPLORE_WARN` | Set to `0` to disable the non-blocking lead explore-delegation soft hint |
| `DGATE_TODO_AUTO_REGISTER` | Set to `0` to disable automatic `.herdr/todo-path` registration on PostToolUse (`dg hook --collect`) |

### Serve & Cloudflare Access

| Variable | Purpose |
| :--- | :--- |
| `DGATE_CF_ACCESS_TEAM` | Cloudflare Access team/issuer setting for `dg serve`; CLI flag wins |
| `DGATE_CF_ACCESS_AUD` | Allowed Cloudflare Access JWT audience(s); CLI flag wins |
| `DGATE_CF_ACCESS_EMAIL` | Allowed email claim(s) for Cloudflare Access; CLI flag wins |
| `DGATE_WAKE_STATE_FILE` | Auto-wake toggle persistence file for `dg serve` |

### Binary & Tooling

| Variable | Purpose |
| :--- | :--- |
| `HC_BIN` | Override the `hc` executable path used by CLI integrations |
| `PI_CODING_AGENT_DIR` | `pi` session/usage root for isolated verification workers (default `~/.pi/agent-verify`) |
| `DGATE_BIN_DIR` | Target directory used by `scripts/install-global.ts` (default `~/.local/bin`) |
| `DG_COLLECT_BIN` | `dg` binary path used by the optional pi `dg-collect` extension |

> [!CAUTION]
> **Never commit API keys to this repository.** Inject credentials exclusively via environment variables; `.env*` files are excluded by `.gitignore`.

</details>

---

## Security & Isolation

| Defense Layer | Mechanism |
| :--- | :--- |
| **Resource Guard (Pre-Block)** | `dg hook --guard` caps `git worktree add` (default `5`, `.herdr/limits.json` `maxWorktrees` / `DGATE_MAX_WORKTREES`) and blocks shell writes outside configured `writeRoots` (sample: [docs/limits.sample.json](docs/limits.sample.json)). |
| **Fail-Closed Readonly Guard** | `.agents/hooks.json` blocks writes, delegation, dangerous flags (`--dangerously-skip-permissions`), and control-char injection for `HERDR_READONLY=1` workers (denies on guard error). |
| **Fail-Open Telemetry** | `PostToolUse` collection errors never block worker execution. |
| **Readonly Tool Pinning** | `pi` explore workers automatically receive `--tools read,grep,find,ls --exclude-tools edit,write`. |
| **Session & Dry-Run Isolation** | Session names validated against `^[a-z0-9_-]{1,32}$` + 6-hex suffix; `--dry-run` runs on an in-memory `:memory:` SQLite DB. |

<details>
<summary><b>Deep Dive: Lifecycle Watchdog, Fail-Closed Verdict, DDL v2, Checkpoints &amp; Secret Redaction</b></summary>

- **Execution Lifecycle & `dg wrap` Watchdog** — Runs workers in a detached process group, commits outcomes atomically (`commitWrapOutcome`) with `--expected-gen`/`--expected-attempt` fencing, enforces artifact contracts (`--require-artifact`, `--require-nonempty`), monitors stalls (`--stall-ms 300s`, `--stall-action kill|warn`), harvests per-CLI token/cost usage (`pi`, `devin`, `agy`, `claude`, `codex` + optional `pricing.json`, sample: [docs/pricing.sample.json](docs/pricing.sample.json)), auto-retries transient failures (`--retry`, default `1`, excludes stall/timeout), and classifies 11 `FailureCause` types while isolating `config_error`/`interrupted` from EWMA pollution.
- **Fail-Closed Verdict & `dg retro`** — `.herdr/verify/<fork_id>-verdict.json` (`schema_version: 1`, `pass|rework|fail|human`, `P0|P1|P2|info`) enforces schema, `fork_id`/HEAD binding, and contradiction checks via `dg backprop` (invalid/stale/replay/`human` parks at `waiting_human` with `exit 3`). `dg retro` emits redacted retrospectives for retry briefs.
- **DDL v2 & Deduplicated Timing** — Auto-migrates v1 DBs via `VACUUM INTO` backup + single transaction (`PRAGMA user_version = 2`), adding `fork_intervals` so `dg stats --timing` unions overlapping parallel worker spans cleanly.
- **Git-Native Worktree Checkpoints & `dg report`** — `dg checkpoint create|verify|restore` snapshots binary diffs + untracked files (12 MiB cap) with SHA-256 manifests; `dg worktree remove` physically cannot delete without verified checkpoint (`exit 4`, no bypass flag). `dg report` runs strictly read-only (`PRAGMA query_only`).
- **3-Layer Secret Defense** — Header-only API auth (`x-goog-api-key`), sanitized child environments (`--sanitize-env` strips `*_API_KEY|_TOKEN|_SECRET|_PASSWORD|_PRIVATE_KEY`), and global `redactSecrets` scrubbing across logs, snippets, verdicts, and retros.

</details>

---

## Rust v2 Workspace & Optional GPUI App

Rust v2 is the **sole implementation** of `dgate` (Node v1 removed; see [docs/v2-ssot-migration.md](docs/v2-ssot-migration.md)). Headless CLI builds never compile GUI crates:

```toml
default-members = ["crates/dgate-core", "crates/dgate-cli"]
```

- `cargo build --release` builds only the default members (`target/release/dg` and `target/release/dgate`).
- `cargo build --release --workspace` builds the CLI plus `dgate-tui` and optional `dgate-gui`; this is exactly what `npm run build` runs.
- **Optional GPUI Desktop App (`crates/dgate-gui`)**: GPU-accelerated native control app built on [gpui 0.2.2](https://www.gpui.rs/) with per-repo tabs, resizable panels, 5-role live telemetry, Sublead clusters, Decision Gate bars, and two-step confirmed worker stop (`npm run gui:build` or `npm run dgate-gui`).
- **CI platform coverage:** `dgate-gui` (GPUI desktop app) is built and tested in CI on macOS (`--workspace`); Linux and Windows CI test `dgate-core`, `dgate-cli`, and `dgate-tui` only (GUI builds on Linux/Windows are platform-dependent / optional).

### Verification

| Suite | Count | Command |
| :--- | :--- | :--- |
| **Rust workspace** (`dgate-core` 376 · `dgate-cli` 88 · `dgate-tui` 46 · `dgate-gui` 46; baseline) | **556 tests** | `cargo test --workspace` |
| **Node suites** (`tests/install-global.test.ts` 10 · `tests/onboarding-docs.test.ts` 10) | **20 tests** | `node --test tests/*.test.ts` |
| **Total (CI baseline)** | **576 tests** | `npm test` |
| **Dashboard UI Gate** (Playwright Chromium: KLIC tokens, Dark/Light DOM contrast audit, header/modal a11y, key security) | **16 checks** | `npm run ui-gate` |

---

## Documentation & Manuals Hub

Start at the [Documentation Hub](docs/README.md), then choose the shortest manual for your role:

| Reader / Goal | Start Here | Then Use |
| :--- | :--- | :--- |
| First-time user | [Getting Started](docs/tutorials/getting-started.md) | [TUI & GUI Monitoring](docs/how-to/tui-and-gui-monitoring.md) |
| Solo developer without `hc` | [Zero-hc Solo Onboarding](docs/tutorials/zero-hc-solo-onboarding.md) | [Troubleshooting](docs/reference/troubleshooting.md) |
| Multi-CLI Team Lead | [First Parallel Run](docs/tutorials/first-parallel-run.md) | [Pipeline & Merge Train](docs/how-to/pipeline-and-merge-train.md) |
| Remote/Web Operator | [Web Dashboard & Remote Access](docs/how-to/web-dashboard-and-remote.md) | [Security & Guard Hooks](docs/how-to/security-and-guard-hooks.md) |
| AI Agent Integrator | [`llms.txt`](llms.txt) | [`llms-full.txt`](llms-full.txt), [CLI Reference](docs/reference/cli-reference.md), [Environment Variables](docs/reference/environment-variables.md), [Exit Codes](docs/reference/exit-codes.md) |
| Architecture reader | [Architecture & Mental Model](docs/explanation/architecture-and-mental-model.md) | [Configuration Schemas](docs/reference/configuration-schemas.md) |

> [!TIP]
> **Need Help?** The [Documentation Hub](docs/README.md) contains a 30-second path chooser, a “What works without `hc`?” matrix, a complete sitemap, and a first-day verification checklist. For failures, go straight to [Troubleshooting](docs/reference/troubleshooting.md); for exact CLI syntax use [CLI Reference](docs/reference/cli-reference.md). When giving repository context to an LLM, prefer [`llms.txt`](llms.txt) for a concise brief and [`llms-full.txt`](llms-full.txt) for the full manual.

---

## License & Credits

- **License** — [MIT License](LICENSE) (independent Rust v2 codebase; third-party Cargo crates retain their respective permissive licenses).
- **Visual Layout Inspiration** — Early TUI topology concepts were visually inspired by [leecg39/Gemini_trick](https://github.com/leecg39/Gemini_trick); all `dgate` v2 Rust code, Decision Gate logic, rosters, and web/GPUI dashboards are independently implemented.
- **Guardrail Inspiration** — Execution guardrails, checkpoints, and telemetry patterns inspired by [Tencent/LoopForge](https://github.com/Tencent/LoopForge) (analysis: [docs/loopforge-references.md](docs/loopforge-references.md)).
- **Optional Companion Skills** *(under their respective licenses)*: [mistology](https://github.com/chldbwnstm/mistology) · [NeverStuck](https://github.com/chldbwnstm/NeverStuck) · [sdd-tool](https://github.com/JakeB-5/sdd-tool) *(initial specs)* · [todo-flow](https://github.com/JakeB-5/todo-flow) *(follow-up tracks)* · [Effort-Router](https://github.com/acc0mplish/Effort-Router)
