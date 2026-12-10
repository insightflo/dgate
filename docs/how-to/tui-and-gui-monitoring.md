[Docs Hub](../README.md) · [Workflow](../WORKFLOW.md) · [Web Dashboard and Remote](./web-dashboard-and-remote.md)

# How to Monitor with the TUI, GUI, and Web Dashboard

`dgate` has three monitoring surfaces. They share the same local evidence — SQLite router telemetry, live process/session data, repo/worktree state — but optimize for different operator contexts.

Choose the lightest surface that answers your question:

- Use `dgate-tui` when you are already in a terminal or SSH session.
- Use `dgate-gui` when you want a desktop operations window with controlled worker actions.
- Use `dg serve` when you want a browser dashboard, mobile-friendly inspection, or a carefully hardened remote endpoint.

## 1. Comparison matrix

| Surface | Rendering | Latency / cadence | Controls | Remote access | CI / headless support | OS CI coverage |
|---|---|---|---|---|---|---|
| `dgate-tui` | Ratatui terminal UI | 100 ms input events; 2000 ms data refresh | read-only monitor keys | usable over SSH because it is terminal-native | `--demo --snapshot` is the supported headless path | macOS full workspace; Linux/Windows core+cli+tui |
| `dgate-gui` | GPUI desktop window | `--poll-ms`, default 2000 ms, minimum 100 ms | refresh, pause, optional control actions with safe-kill confirmation | desktop-local; not a web remote surface | not the headless path; use TUI snapshot or web snapshot APIs | macOS full workspace; Linux/Windows core+cli+tui |
| `dg serve` | browser dashboard backed by HTTP + Server-Sent Events | `--poll-ms`, default 1500 ms, clamped 500–10000 ms | browser views plus explicitly gated local JSON POST actions | loopback by default; remote only behind explicit Zero-Trust hardening | good for curl smoke checks and browser automation | macOS full workspace; Linux/Windows core+cli+tui |

“Read-only” here means the monitor does not mutate the SQLite database. GUI control actions can still ask `hc` to act on workers when the operator explicitly enables control.

## 2. `dgate-tui`: terminal monitor

### 2.1 Flag table

| Flag | Default | Meaning |
|---|---:|---|
| `--watch <path>` / `-w <path>` | unset | watch a specific path or session source |
| `--watch-db <path>` / `--db <path>` | resolved dgate DB | read telemetry from a specific SQLite database |
| `--repo <dir>` / `--project <dir>` | current project context | scope repository/project display |
| `--all` / `-a` | off | broaden the display across available scopes |
| `--demo` | off | use deterministic demo data |
| `--snapshot` | off | render one headless snapshot and exit |
| `--cols <n>` | `140` | snapshot/render width |
| `--rows <n>` | `40` | snapshot/render height |
| `--time <seconds>` | `10.0` | demo/snapshot time budget |
| `--help` / `-h` | — | print help and exit `0` |

Bad flags exit `2`.

### 2.2 Exact keymap

| Key | Action |
|---|---|
| `q` / `Q` | quit |
| `ㅂ` | quit alias for Korean IME input |
| `Ctrl+C` | quit |
| `a` / `A` | aggregate/all-view action |
| `r` / `R` | refresh |
| `←` / `→` | horizontal navigation |
| `Tab` | next focus/panel |
| `Shift+Tab` / `BackTab` | previous focus/panel |
| `1` / `2` / `3` / `4` | jump directly to compact tabs 1–4 |

Cadence: input events are sampled every 100 ms; data refreshes every 2000 ms.

The TUI always opens the DB read-only. It does not provide a hidden write path, and it does not read GUI-only environment variables.

### 2.3 Non-TTY and CI behavior

Interactive `dgate-tui` requires a TTY. In CI, a pipe, or another non-TTY context:

- interactive launch exits `2`;
- terminal initialization/render failure exits `1`;
- `--help` exits `0`.

Use the deterministic headless capture command:

```bash
dgate-tui --demo --snapshot --cols 140 --rows 40
```

For a compact CI smoke test:

```bash
dgate-tui --demo --snapshot --cols 100 --rows 30 --time 1.0
```

This command is the correct answer to “can we render the monitor in CI?” Do not allocate a pseudo-TTY just to test the dashboard when a snapshot is enough.

### 2.4 Useful terminal recipes

Watch the default local state:

```bash
dgate-tui
```

Use an isolated database and explicit repo scope:

```bash
dgate-tui --db /tmp/dgate-tutorial.db --repo /path/to/repo
```

Demo mode for training or screenshots:

```bash
dgate-tui --demo
```

Broaden across scopes:

```bash
dgate-tui --all
```

## 3. `dgate-gui`: desktop operations window

### 3.1 Flag table

| Flag | Default | Meaning |
|---|---:|---|
| `--db <path>` | resolved dgate DB | read telemetry from a specific SQLite database |
| `--repo <dir>` | current project context | scope repository/project display |
| `--roster <path>` | roster discovery chain | use a specific roster for model/worker context |
| `--poll-ms <ms>` | `2000` | data refresh interval; minimum accepted value is `100` |
| `--watch-only` | off | monitor without enabling operator control affordances |
| `--demo` | off | use deterministic demo data |
| `--help` / `-h` | — | print help and exit `0` |

Bad flags print help and exit `2`.

### 3.2 Window and keyboard contract

Window specifications:

- initial size: `1240×780`;
- minimum size: `640×480`;
- title identifies the dgate monitor.

Keyboard shortcuts:

| Key | Action |
|---|---|
| `Tab` / `Shift+Tab` | cycle focus |
| `Enter` | open/close detail view |
| `Esc` | close detail view |
| `Space` | pause/resume refresh |

### 3.3 UI controls

The GUI exposes explicit operator controls:

- `LIVE` / `DEMO` toggle;
- `새로고침` (Refresh);
- `일시정지` (Pause);
- `제어 허용` (Allow Control);
- two-step worker interruption with `정말 중단?` (“really interrupt?”).

The kill path is deliberately narrow:

1. control must be enabled;
2. the worker must be on the known-worker allowlist;
3. interruption is argv/address based rather than arbitrary process killing;
4. the GUI calls `hc kill <addr>` only after the two-step confirmation.

### 3.4 `hc` binary limitation

`dgate-gui` invokes the literal binary name `"hc"` from `PATH`. It does **not** honor `HC_BIN`.

Practical consequences:

- if `hc` is not on `PATH`, GUI control actions cannot work even if CLI commands use `HC_BIN` successfully;
- do not rely on a shell alias; GUI process resolution needs a real executable in `PATH`;
- use `--watch-only` when running on a machine where `hc` is intentionally unavailable.

## 4. Background monitor sessions through `hc`

A persistent monitor is useful when you want the dashboard to survive your current shell or when you want to attach from multiple terminals.

### 4.1 Global monitor session

Attach to the conventional global monitor session:

```bash
hc attach dg-monitor
```

Detach without killing it:

```text
Ctrl+\
```

If the session does not exist yet, start it according to your local `hc` workflow, for example by running `dgate-tui` inside a background `hc` session named `dg-monitor`.

### 4.2 Per-repository monitor sessions

Use the naming convention:

```text
dg-monitor-<repo>
```

`hc` session names are capped at 32 characters. Keep `<repo>` at 20 characters or fewer so the full name fits with the `dg-monitor-` prefix.

Examples:

| Repository directory | Session name |
|---|---|
| `dgate` | `dg-monitor-dgate` |
| `customer-portal` | `dg-monitor-customer-portal` |
| `very-long-repository-name` | truncate the repo portion, e.g. `dg-monitor-very-long-repository` |

Per-repo monitors are easier to reason about when several repos have workers with similar labels.

## 5. Choosing the right surface mid-incident

| Question | Best surface | Why |
|---|---|---|
| “Is anything alive right now?” | `dgate-tui` | fastest terminal glance |
| “Can I capture a stable image in CI?” | `dgate-tui --demo --snapshot` | deterministic non-TTY render |
| “Which worker should I carefully interrupt?” | `dgate-gui` | explicit control gate + two-step confirmation |
| “Can I inspect from a phone?” | `dg serve` | mobile compact chat chrome and browser rendering |
| “Can another machine reach this?” | `dg serve` behind Cloudflare Tunnel/Access | only after following the Zero-Trust guide |
| “I only have SSH.” | `dgate-tui` | terminal-native and lightweight |

## 6. Monitoring hygiene

1. Prefer read-only monitoring before enabling control.
2. Keep `--poll-ms` near defaults unless you have a reason; very low intervals increase noise and local load.
3. Do not paste tokens or private network addresses into labels, prompts, or session names.
4. Use `--demo` when teaching or screenshotting so real worker names and repositories do not leak.
5. Remember the exit-code caveat: some `dg` fatal paths print fallback output and exit `0`. Monitor commands are mostly unaffected, but automation should inspect output text as well as status.

## 7. Troubleshooting

| Symptom | Likely cause | Fix |
|---|---|---|
| TUI exits `2` in CI | non-TTY interactive launch | use `--demo --snapshot` |
| TUI exits `1` | terminal initialization/rendering failure | use a simpler terminal or snapshot mode |
| GUI control buttons do nothing | control not enabled or worker not allowlisted | enable `제어 허용` and use the two-step confirmation |
| GUI cannot kill a worker | literal `hc` missing from `PATH` | install/expose `hc` on `PATH` or run `--watch-only` |
| GUI feels laggy | poll interval too low or too much live data | raise `--poll-ms` toward the 2000 ms default |
| web dashboard needed remotely | direct bind is intentionally loopback-only | follow [Web dashboard and remote](./web-dashboard-and-remote.md) |
