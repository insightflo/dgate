[Docs Hub](../README.md) · [Workflow](../WORKFLOW.md) · [TUI and GUI Monitoring](./tui-and-gui-monitoring.md)

# How to Use the Web Dashboard and Expose It Remotely

`dg serve` turns local `dgate` state into a browser dashboard. It is designed to be safe by default:

- binds only to `127.0.0.1`;
- uses Server-Sent Events (SSE) for live snapshots;
- keeps writes behind local JSON-gated POST endpoints;
- can be hardened for remote access with Cloudflare Tunnel plus Cloudflare Access JWT validation.

Use remote exposure only when you actually need it. A local browser on the same machine is the default and lowest-risk mode.

## 1. Architecture at a glance

```text
SQLite state + repo/worktree/session evidence
        |
        v
   dg serve (127.0.0.1)
        |
        +-- GET /api/snapshot      one JSON snapshot
        +-- GET /api/stream        SSE event: snapshot
        +-- GET /                  dashboard HTML/JS
        |
        v
   browser Topology / Factory views
```

Dashboard features include:

- **Topology view** for lead/sublead/worker relationships;
- **Factory view** for operational lanes and throughput-style inspection;
- Dark/Light theme selection;
- mobile compact chat chrome;
- TODO panel integration with filtering and sorting;
- optional autonomous lead wake-up controls.

The server does not bind to `0.0.0.0` for convenience. Remote access is a deliberate hardening exercise, not a flag that accidentally exposes the machine.

## 2. Start the local dashboard

```bash
dg serve --port 4747 --repo /path/to/repo
```

Open:

```text
http://127.0.0.1:4747/
```

Useful smoke checks:

```bash
curl -s http://127.0.0.1:4747/api/snapshot
curl -N http://127.0.0.1:4747/api/stream
```

Stop with `Ctrl+C`.

If the bind fails, inspect stderr/stdout carefully. Current CLI behavior can print fatal/fallback text with exit `0` on some fatal paths, so scripts should not rely on exit status alone.

## 3. Complete `dg serve` flag table

| Flag | Default | Meaning |
|---|---:|---|
| `--port <port>` | `4747` | loopback HTTP port |
| `--repo <dir>` | current repo context | repository scope for state, TODO discovery, and worker context |
| `--db <path>` | resolved dgate DB | SQLite database path |
| `--poll-ms <ms>` | `1500` | snapshot/SSE cadence; clamped to `500–10000` |
| `--scope-tabs <n>` | `4` | number of scope tabs in the dashboard |
| `--public-origin <url>` | unset | external origin used when the dashboard is intentionally exposed through a tunnel/proxy |
| `--cf-access-team <team>` | unset | Cloudflare Access team/domain configuration |
| `--cf-access-aud <aud>` | unset | expected Cloudflare Access JWT audience |
| `--cf-access-email <email>` | unset | allowed Access email identity; use a placeholder-controlled team value, never a personal address in docs or tickets |
| `--auto-wake` | off | enable autonomous lead wake-up behavior |
| `--auto-wake-idle-secs <s>` | `60` | idle threshold before wake evaluation |
| `--auto-wake-solo-secs <s>` | `180` | solo-grace threshold before wake evaluation |
| `--auto-wake-cooldown-secs <s>` | `300` | cooldown between automatic wakes; clamped/validated in the implementation range `30–86400` |
| `--auto-wake-max <n>` | `3` | maximum automatic wake count; validated range `1–20` |
| `--auto-wake-state <path>` | default wake state path | persist per-repo wake toggle state |

Environment variables exist for several remote and wake settings. CLI flags win over environment variables when both are present.

## 4. HTTP and SSE endpoint contract

### 4.1 Read-only GET endpoints

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/` | dashboard shell |
| `GET` | `/index.html` | same dashboard shell path |
| `GET` | `/api/snapshot` | current state snapshot as JSON |
| `GET` | `/api/footprint` | filesystem footprint/audit view |
| `GET` | `/api/tasks?repo=<repo>&todo=<path>` | TODO/task data for a repo and optional TODO source |
| `GET` | `/api/stream` | SSE stream emitting `event: snapshot` at the configured poll cadence |
| `GET` | `/api/lead/screen` | current lead terminal/screen evidence when available |
| `GET` | `/api/notify` | notification state/stream surface |

Unknown GET paths return `404`.

### 4.2 Local-JSON-gated POST endpoints

| Method | Path | Purpose |
|---|---|---|
| `POST` | `/api/tasks/location` | set the repo-specific TODO location; this is the only repository-file write path and writes `.herdr/todo-path` |
| `POST` | `/api/lead/send` | send input to the lead session when available |
| `POST` | `/api/lead/attach` | attach/select a lead session |
| `POST` | `/api/footprint/scan` | trigger a footprint scan |
| `POST` | `/api/wake/toggle` | toggle auto-wake state |
| `POST` | `/api/wake/now` | request immediate lead wake evaluation |

Unknown POST paths return `404`. Non-GET/POST methods return `405`.

“Local-JSON-gated” means these are not open arbitrary write APIs. Treat them as operator actions for the local dashboard, not as a public automation API. When exposing the service remotely, Cloudflare Access validation is the outer control plane and these endpoints should remain conservative.

## 5. Server-Sent Events behavior

`/api/stream` emits snapshot events using the configured `--poll-ms` cadence:

```bash
curl -N http://127.0.0.1:4747/api/stream
```

Expected event shape:

```text
event: snapshot
data: {...one JSON snapshot...}
```

The default cadence is 1500 ms. Values below 500 ms are clamped up to 500 ms; values above 10000 ms are clamped down to 10000 ms.

Use SSE for live views. Use plain `/api/snapshot` for scripts that only need one sample.

## 6. TODO panel integration

The dashboard can discover TODO/task state from common project layouts:

- `TODO.md`
- `.sdd/`
- `.todo-flow/`

You can override the location explicitly:

```bash
dg todo-location --repo /path/to/repo -- ".todo-flow/tracks"
```

Inspect the effective setting:

```bash
dg todo-location --repo /path/to/repo -- show
```

Clear the override:

```bash
dg todo-location --repo /path/to/repo -- clear
```

The web UI exposes a TODO status filter and sorting toolbar so you can focus on active, blocked, or review-ready work without editing the underlying files from the browser.

`DG_REPO` can supply the repo when `--repo` is omitted, but explicit `--repo` is clearer in documentation and scripts. The mode/spec token must follow `--`; bare positional tokens before the separator are usage errors.

## 7. Remote access with Cloudflare Tunnel + Access

### 7.1 Threat model

The remote dashboard can expose repository names, worker prompts, file paths, TODO content, and operator actions. Treat it as sensitive infrastructure.

Minimum requirements for remote exposure:

1. keep `dg serve` bound to loopback;
2. terminate remote access at Cloudflare Tunnel;
3. require Cloudflare Access authentication;
4. validate the Access JWT locally in `dg serve`;
5. restrict the accepted email identity;
6. use a stable `--public-origin` so generated links and browser behavior match the external URL.

Never use a private tailnet IP, personal email, or real team secret in documentation, issues, prompts, or committed examples. Use placeholders such as `<team>`, `<access-audience>`, and `<operator-email>`.

### 7.2 Configure Access validation

CLI form:

```bash
dg serve \
  --port 4747 \
  --repo /path/to/repo \
  --public-origin "https://dgate.example.com" \
  --cf-access-team "<team>" \
  --cf-access-aud "<access-audience>" \
  --cf-access-email "<operator-email>"
```

Environment-variable form:

```bash
export DGATE_CF_ACCESS_TEAM="<team>"
export DGATE_CF_ACCESS_AUD="<access-audience>"
export DGATE_CF_ACCESS_EMAIL="<operator-email>"

dg serve \
  --port 4747 \
  --repo /path/to/repo \
  --public-origin "https://dgate.example.com"
```

Precedence rule: CLI flags win over `DGATE_CF_ACCESS_TEAM`, `DGATE_CF_ACCESS_AUD`, and `DGATE_CF_ACCESS_EMAIL`.

### 7.3 What is validated

The Cloudflare Access guard validates a JWT using RS256 and checks the important claims:

- `iss` — expected issuer for the configured team;
- `aud` — expected Access application audience;
- `exp` — expiration;
- `nbf` — not-before time;
- `email` — allowed operator email when configured.

This is real token validation, not a string comparison of a tunnel hostname.

### 7.4 Loopback bypass nuance

Loopback requests can bypass the remote Access requirement because the local operator is already on the machine. This is convenient for local use but important operationally:

- do not expose a bypassable proxy path that forwards remote traffic as loopback without preserving Access validation;
- test remote enforcement from a non-loopback client;
- keep local dashboard use and remote dashboard use clearly separated in runbooks.

### 7.5 Tunnel shape

A typical development tunnel shape is:

```bash
cloudflared tunnel --url http://127.0.0.1:4747
```

For production-like use, prefer a named tunnel and an Access application configured in your Cloudflare Zero Trust account. The exact Cloudflare account setup is outside `dgate`; the `dg serve` responsibility is JWT validation and loopback-only origin binding.

### 7.6 Remote smoke-test checklist

After configuration:

1. `curl` the local snapshot and confirm it works:

   ```bash
   curl -s http://127.0.0.1:4747/api/snapshot
   ```

2. Open the public origin in a browser and confirm the Access challenge appears before the dashboard.
3. Confirm an unauthenticated/incorrect identity cannot reach protected dashboard endpoints.
4. Confirm the correct identity can load `/` and `/api/snapshot`.
5. Confirm `/api/stream` continues emitting events.
6. Test a write-capable POST only if you intentionally need remote control.

## 8. Autonomous lead wake-up

Auto-wake lets the dashboard nudge an idle lead session when work appears stalled. It is useful for supervised automation, but it must be bounded.

Enable it explicitly:

```bash
dg serve \
  --repo /path/to/repo \
  --auto-wake \
  --auto-wake-idle-secs 60 \
  --auto-wake-solo-secs 180 \
  --auto-wake-cooldown-secs 300 \
  --auto-wake-max 3
```

Threshold concepts:

- **idle threshold**: how long ordinary inactivity lasts before wake evaluation;
- **solo grace**: extra grace period when the lead is operating solo rather than coordinating active workers;
- **cooldown**: minimum spacing between automatic wake attempts;
- **max cap**: hard bound on automatic wake count.

Persistent per-repo toggle state can be stored through:

```bash
dg serve \
  --repo /path/to/repo \
  --auto-wake-state /path/to/repo/.herdr/wake-state.json
```

or:

```bash
export DGATE_WAKE_STATE_FILE=/path/to/repo/.herdr/wake-state.json
```

Keep the state file inside project-controlled operational storage such as `.herdr/` when it is repo-specific. Do not commit machine-specific state if your team treats `.herdr` runtime files as local artifacts.

## 9. Operational recipes

### 9.1 Local-only development dashboard

```bash
dg serve --port 4747 --repo /path/to/repo --poll-ms 1500
```

### 9.2 Isolated database dashboard

```bash
dg serve \
  --port 4747 \
  --repo /path/to/repo \
  --db /tmp/dgate-tutorial.db
```

### 9.3 Remote-read-mostly dashboard

```bash
dg serve \
  --port 4747 \
  --repo /path/to/repo \
  --public-origin "https://dgate.example.com" \
  --cf-access-team "<team>" \
  --cf-access-aud "<access-audience>" \
  --cf-access-email "<operator-email>"
```

“Read-mostly” is an operator policy, not a separate server mode: use the dashboard for GET/SSE inspection and avoid remote POST actions unless they are necessary.

### 9.4 Auto-wake with conservative bounds

```bash
dg serve \
  --repo /path/to/repo \
  --auto-wake \
  --auto-wake-idle-secs 120 \
  --auto-wake-solo-secs 300 \
  --auto-wake-cooldown-secs 600 \
  --auto-wake-max 2
```

## 10. Troubleshooting

| Symptom | Likely cause | Action |
|---|---|---|
| browser cannot connect locally | server not running or wrong port | start with `dg serve --port 4747`; test `/api/snapshot` |
| remote tunnel reaches a blank/error page | `--public-origin` missing or tunnel target wrong | set the exact external origin and verify tunnel forwards to `127.0.0.1:4747` |
| Access token rejected | wrong team, audience, expired token, or email mismatch | compare configured values; never log the token itself |
| loopback succeeds but remote fails | expected loopback bypass or Access policy issue | test from a non-loopback client and inspect Access policy |
| POST returns `404` | unknown write path | use only the documented POST table |
| method returns `405` | endpoint only supports GET/POST contract | switch to the documented method |
| SSE feels delayed | poll interval too high | lower `--poll-ms`, remembering the 500 ms floor |
| SSE is noisy/high-frequency | poll interval too low | raise it toward the 1500 ms default |
| wake happens too often | thresholds/cooldown too aggressive | raise idle/solo/cooldown or lower `--auto-wake-max` |

Next hardening step: [Security and guard hooks](./security-and-guard-hooks.md).
