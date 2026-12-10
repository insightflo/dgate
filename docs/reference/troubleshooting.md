# Troubleshooting Runbook

[← Docs Hub](../README.md) · [CLI Reference](./cli-reference.md) · [Environment Variables](./environment-variables.md) · [Exit Codes](./exit-codes.md) · [Configuration Schemas](./configuration-schemas.md)

Use this runbook when dgate installation, dispatch, workers, verification, checkpoints, dashboards, or flag parsing misbehave. Every entry follows the same shape: **Symptom → Root Cause → Verify → Fix**.

Before changing limits or bypassing a guard, capture the safe [1-minute zero-secret diagnostic bundle](#1-minute-zero-secret-diagnostic-bundle). Never paste API keys, real email addresses, personal absolute paths, or private network addresses into issue reports.

## Install and PATH

### `dg: command not found`, `dgate-tui` missing, or `dgate-gui` missing

**Symptom** — The shell cannot find the binary, or only one of the CLI/TUI/GUI surfaces exists.

**Root cause** — The binary was not built, was built into a target directory not on `PATH`, or the workspace build omitted the GUI target. The platform support contract is: `dgate-gui` (GPUI desktop app) is built and tested in CI on macOS (`--workspace`); Linux and Windows CI test `dgate-core`, `dgate-cli`, and `dgate-tui` only (GUI builds on Linux/Windows are platform-dependent / optional).

**Verify**

```sh
command -v dg || true
command -v dgate-tui || true
command -v dgate-gui || true
ls -l target/release/dg target/release/dgate-tui target/release/dgate-gui 2>/dev/null || true
```

**Fix**

1. Build the intended workspace targets from the repository root. Use a workspace build when the GUI is required:

   ```sh
   cargo build --workspace --release
   ```

2. Put the intended binary directory on `PATH` or invoke explicit paths in wrappers.
3. Reopen the shell or refresh its command hash:

   ```sh
   hash -r 2>/dev/null || true
   ```

4. If only the GUI is missing on Windows/Linux, treat it as an optional platform-dependent GUI build issue rather than a CLI database problem; CI covers the GUI workspace build on macOS.

### Moved repository or `cargo clean` broke path-bound wrappers

**Symptom** — Existing tmux/hc/worker wrappers fail with “no such file or directory” even though the repository still exists somewhere else.

**Root cause** — Wrapper argv captured an absolute path into a previous repository checkout or into `target/release`, and the path disappeared when the checkout moved or the target directory was cleaned.

**Verify**

```sh
git worktree list
command -v dg || true
ps -o pid,stat,command -ax | grep '[d]g wrap' || true
```

Look for wrapper commands containing paths that no longer exist.

**Fix**

1. Rebuild the binary at the current location.
2. Update wrapper scripts and shell profiles to use either a stable installed location or `command -v dg` resolution at launch time.
3. Restart stale workers; editing a new binary does not mutate argv of already-running processes.
4. If the old worktree is no longer needed, follow the checkpoint-gated cleanup path in [Worktree checkpoint exit 4 and orphan recovery](#worktree-checkpoint-exit-4-and-orphan-recovery).

### Stale-binary stderr warning after `git pull`

**Symptom** — Commands still run, but stderr warns that the binary appears stale relative to the repository.

**Root cause** — The running binary's modification time predates a repository update. `dg` warns because command behavior may no longer match checked-in code or documentation.

**Verify**

```sh
stat -f '%Sm %N' "$(command -v dg)" 2>/dev/null || stat -c '%y %n' "$(command -v dg)" 2>/dev/null || true
git log -1 --format='%h %cI %s'
```

**Fix**

Rebuild and reinstall/relink the binary, then repeat the command. Do not ignore this warning when diagnosing flag behavior: parser changes are exactly the kind of drift that produces confusing results.

## `dg setup` and roster

### `dg setup --yes` preserved the old roster instead of overwriting it

**Symptom** — You expected setup to regenerate `roster.json`, but the old worker/model entries remain.

**Root cause** — This is intentional. `--yes` accepts noninteractive setup but preserves a valid existing roster. Only `--yes --force` overwrites it.

**Verify**

```sh
dg setup --check --json
```

Inspect the roster path and validity fields in the JSON output.

**Fix**

- To preserve the roster: no action needed.
- To deliberately replace it:

  ```sh
  dg setup --yes --force
  ```

Back up the existing roster first if it contains manual tuning.

### Corrupt `roster.json` or worker entries no longer match installed CLIs

**Symptom** — Setup reports invalid roster state; dispatch/explore cannot select workers; worker names or models look wrong.

**Root cause** — Hand-edited JSON may be malformed, roles may use noncanonical spellings, or worker CLIs may have moved/been uninstalled.

**Verify**

1. Parse the file with a local JSON validator.
2. Run:

   ```sh
   dg setup --check --json
   ```

3. Confirm the worker executables are discoverable through either `PATH` or the relevant variables: `PI_BIN`, `DEVIN_BIN`, `AGY_BIN`, `CLAUDE_BIN`, `CODEX_BIN`, `HERDR_BIN`, or `HERDR_PI_BIN`.

**Fix**

1. Restore the last known-good roster or copy the structure from [roster example](../../.herdr/roster.example.json).
2. Use canonical role spellings: `lead`, `sublead`, `explore`, `coder`, `verifier`, `advisor`.
3. Keep producer and verifier in different model families for independent verification.
4. Prefer environment variables for machine-local executable paths rather than committing personal paths.
5. Re-run `dg setup --check --json` and inspect the JSON.

### Why does `~/.config/herdr-quad/` exist?

**Symptom** — A user-level `herdr-quad` configuration directory appears even when working inside a repository.

**Root cause** — dgate separates user-local operational configuration from repository files. The directory can hold `roster.json` and `secrets.env`; repository-local `.herdr` files hold project state and policy.

**Verify**

```sh
ls -la ~/.config/herdr-quad 2>/dev/null || true
```

Do not print `secrets.env` contents.

**Fix** — Usually none. If migrating machines, copy only nonsecret configuration deliberately and recreate secrets through the target machine's secret mechanism. Never commit `secrets.env`.

### CLI not detected by setup even though it is installed

**Symptom** — `dg setup --check --json` reports a worker CLI as absent, but you can run it manually.

**Root cause** — Setup runs in a different shell/PATH context, the binary is an alias rather than an executable, or a wrapper points to a moved installation.

**Verify**

```sh
command -v pi || true
command -v devin || true
command -v agy || true
command -v claude || true
command -v codex || true
printf 'PATH=%s\n' "$PATH"
```

**Fix**

1. Install or expose real executables rather than shell aliases.
2. Set the explicit binary variable, for example `PI_BIN` or `DEVIN_BIN`, in the environment that launches dgate.
3. Restart the controlling terminal/session after changing PATH.
4. Re-run setup and keep the JSON output for comparison.

## Dispatch and strict mode

### Exit 2: `strict 모드: --brief-file 필수` or fork required

**Symptom** — `dg dispatch` exits 2 and reports that a brief file or fork is mandatory in strict mode.

**Root cause** — Strict dispatch is intentionally fail-closed. It requires auditable task input and fork ownership before creating isolated work. Missing `## Standards`, `## Spec`, `## Merge Danger`, `door:`, or `blast_radius:` metadata can also make the brief unacceptable.

**Verify**

```sh
dg dispatch-mode
dg dispatch --task-kind multi_edit --risk medium --brief-file path/to/brief.md --dry-run
```

Check whether the brief contains all required sections and merge-danger metadata.

**Fix**

1. Supply `--brief-file` with a real task brief.
2. Include these sections in the brief:

   ```markdown
   ## Standards

   ## Spec

   ## Merge Danger
   door: two-way
   blast_radius: low
   ```

3. If a fork is required, create/attach the correct fork through the orchestration flow rather than spoofing ownership.
4. Keep strict mode enabled for risky writes; do not weaken it merely to make dispatch pass.

### `DGATE_MAX_WORKTREES` cap reached

**Symptom** — Dispatch exits 2 because the active coding-worktree cap is reached.

**Root cause** — The active-worktree count hit the configured cap, commonly five in strict examples. This is a hard resource/isolation guard.

**Verify**

```sh
git worktree list
dg stats --days 7 --json
printf 'DGATE_MAX_WORKTREES=%s\n' "${DGATE_MAX_WORKTREES:-unset}"
```

**Fix**

1. Finish or reap completed workers.
2. Verify checkpoints before removing obsolete worktrees.
3. Use `dg reconcile`, `dg settle-orphans`, and `dg reap --dry-run` to identify safe cleanup.
4. Only raise the cap after confirming machine capacity and isolation requirements. Do not treat the cap as a nuisance; it prevents uncontrolled parallel writes.

### Brief rejected for missing required sections

**Symptom** — Dispatch planning fails even though the brief file exists.

**Root cause** — Strict validation looks for structure, not just file presence. Missing `## Standards`, `## Spec`, `## Merge Danger`, `door:`, or `blast_radius:` means the orchestrator cannot determine constraints, scope, or merge risk.

**Verify** — Inspect the brief headings and compare them with the required list above. Use a dry run to confirm validation behavior before starting workers.

**Fix** — Repair the brief and rerun dispatch. Do not bypass validation by embedding the missing content in unrelated sections; use the exact headings and metadata keys.

## Worker execution and stalls

### Devin workspace-trust prompt or PTY `SIGTTIN` freeze

**Symptom** — A Devin worker appears frozen. Process state may show `T`, and no progress appears even though the process still exists.

**Root cause** — The worker hit a workspace-trust prompt or attempted to read terminal input while in a background process group. On POSIX terminals that can produce `SIGTTIN`, stopping the process.

**Verify**

```sh
ps -o pid,stat,command -ax | grep '[d]evin' || true
```

A `T` state strongly suggests terminal-stop behavior.

**Fix** — Relaunch through a stdin-closed noninteractive wrapper and explicitly disable workspace-trust interaction:

```sh
sh -c 'exec devin --respect-workspace-trust false --process-model in-process </dev/null'
```

Adapt the rest of the worker arguments after the fixed prefix. Do not type secrets into an interactive prompt embedded in automation.

### `pi --no-session` extension conflicts

**Symptom** — pi workers fail or behave inconsistently when launched without their normal session context; extensions conflict or verification behavior differs between runs.

**Root cause** — The worker is inheriting the operator's interactive agent directory rather than an isolated verification configuration.

**Verify**

```sh
printf 'PI_CODING_AGENT_DIR=%s\n' "${PI_CODING_AGENT_DIR:-unset}"
```

**Fix** — Use the isolated agent directory pattern:

```sh
PI_CODING_AGENT_DIR=~/.pi/agent-verify dg wrap -- <pi-command>
```

Keep verification configuration separate from interactive experimentation.

### Worker appears silent but is not stalled

**Symptom** — `dg wrap` reports silence for the stall window, but the child process group is still consuming CPU.

**Root cause** — Stall detection is not equivalent to “no stdout forever.” Active CPU use can extend the stall window. Long compiles, test runs, or model generation may be silent but productive.

**Verify**

```sh
ps -o pid,ppid,stat,time,command -ax | grep -E '[d]g wrap|[p]i |[d]evin|[a]gy' || true
```

Check whether CPU time continues to increase.

**Fix**

1. Do not kill solely because output is quiet.
2. Increase `--stall-ms` or set `DGATE_STALL_MS` for legitimately long silent phases.
3. Use explicit `--max-ms` when a hard upper bound is required.
4. If CPU time does not advance and the process is in a terminal-stop state, use the SIGTTIN fix above.

### Rate-limit resume must preserve the existing worktree

**Symptom** — A worker hit a provider rate limit. Retrying from scratch loses context or risks conflicting edits.

**Root cause** — Provider throttling interrupted execution, but the worktree still contains the valid partial implementation state.

**Verify**

```sh
git -C /path/to/worktree status --short
git -C /path/to/worktree log -3 --oneline
dg stats --days 1 --json
```

Use the actual worktree path from the dispatch/pipeline state rather than guessing.

**Fix**

1. Resume in the same worktree after the provider limit clears.
2. Preserve branch and uncommitted state until independent verification determines what should be kept.
3. Do not create a second writer against the same scope unless the first is checkpointed and stopped.

## Verification and `backprop` exit 3

### HEAD SHA drift / `--expected-head` mismatch

**Symptom** — `dg backprop --verdict-file ...` exits 3 because the verdict head does not match the expected head.

**Root cause** — The implementation advanced after verification started, the verifier inspected the wrong checkout, or `--expected-head` was copied from an older state.

**Verify**

```sh
git -C /path/to/worktree rev-parse HEAD
cat /path/to/verdict.json
```

Compare `target_head` in the verdict with the current expected head. Do not expose secret contents if any logs are embedded.

**Fix**

1. Stop writes in the affected worktree.
2. Decide whether the newer head invalidates the old verdict. For protected work, treat drift as invalidating.
3. Re-run independent verification against the exact new head.
4. Pass the correct `--expected-head` to `dg backprop`.

### Same-model-family verifier rejection

**Symptom** — Backprop exits 3 even though the verdict says pass.

**Root cause** — The verifier and producer are in the same model family, so the verifier is not independent enough for the fail-closed verification contract.

**Verify** — Inspect `producer_model` in the verdict JSON and the verifier model selected through the active roster, pipeline metadata, or `HERDR_VERIFIER_MODEL`/`HERDR_MODEL` defaults.

**Fix**

1. Assign a verifier from a different model family.
2. Re-run verification; do not simply edit the model fields in an old verdict.
3. Record the corrected pass/fail outcome through `dg backprop`.

### Verdict JSON schema errors

**Symptom** — `dg backprop --verdict-file` rejects the file or automation cannot parse it.

**Root cause** — Required fields are missing or malformed: `schema_version`, `fork_id`, `decision`, `reason`, `findings`, or `target_head` (plus `merge_danger` when `strict` dispatch mode is active, and `producer_model` for sublead cross-model backprop).

**Verify** — Compare the file with [Configuration Schemas](./configuration-schemas.md#4-verdict-json) and validate that it is strict JSON.

**Fix**

1. Regenerate the verdict using the required schema.
2. Use `schema_version: 1`, a `decision` of `pass`/`rework`/`fail`/`human`, a non-empty `reason`, and findings whose severities are limited to `P0`, `P1`, `P2`, or `info`.
3. Bind `target_head` to the exact reviewed 40-character git commit SHA and `fork_id` to the fork passed to `dg backprop`.
4. Never repair a failed verification by editing only the decision label.

### Pass was verified but `closed_by` remains open

**Symptom** — Verification passed, yet ownership still appears open in dashboards or reports.

**Root cause** — The final feedback step was skipped: a pass verdict does not automatically close the loop until `dg backprop` records it.

**Verify**

```sh
dg stats --days 7 --json
dg retro --fork <fork-id>
```

**Fix** — Run `dg backprop` with the correct fork, verdict file, expected head, and model metadata. Then re-check stats/retro.

## Worktree checkpoint exit 4 and orphan recovery

### `dg worktree remove` exits 4

**Symptom** — Worktree deletion is refused with exit 4 even when `--force` was supplied.

**Root cause** — The SHA-256 checkpoint safety gate did not verify. This gate is intentionally stronger than git's force flag. In v2, `--force` is passed only to the underlying `git worktree remove`; it never bypasses the checkpoint gate.

**Verify**

```sh
dg checkpoint verify --dir /path/to/checkpoint-dir
```

Use the same `--checkpoint-root` value originally used if the checkpoint is not in the default location.

**Fix**

1. Create a checkpoint if none exists:

   ```sh
   dg checkpoint create --worktree /path/to/worktree --run-id <run-id>
   ```

2. Verify it:

   ```sh
   dg checkpoint verify --dir /path/to/checkpoint-dir
   ```

3. Only then retry:

   ```sh
   dg worktree remove --worktree /path/to/worktree
   ```

4. If restoration is needed first, use `dg checkpoint restore` with an explicit target.

### Orphaned workers, terminals, or database rows

**Symptom** — Dashboards or `git worktree list` show work that no longer has a live owner, or hc terminals remain after workers finish.

**Root cause** — Crashes, rate limits, terminal closure, or interrupted wrapper processes can leave state behind.

**Verify**

```sh
git worktree list
dg reconcile --json
dg reap --dry-run
dg stats --days 7 --json
```

**Fix**

1. Inspect before deleting: `dg reap --dry-run`.
2. Reap only the intended role/owner scope. For subleads, provide `--owner`.
3. Use `dg settle-orphans` after understanding whether hc integration is available. If avoiding hc, remember the `--no-hc` parser quirk described below.
4. Remove worktrees only through the checkpoint-gated path.

## TUI, GUI, and web dashboard

### `dgate-tui` exits 2 in CI or over a pipe

**Symptom** — Interactive TUI launch fails in a non-TTY environment.

**Root cause** — Interactive terminal rendering requires a TTY. Non-TTY interactive launch is a usage error.

**Verify**

```sh
tty || true
```

**Fix** — Use snapshot/demo mode for automation or captured output:

```sh
dgate-tui --demo --snapshot
```

Use a real terminal for interactive keys. The implemented key surface includes `q`/`Q`/the Korean IME alias `ㅂ`, Ctrl-C, `a`/`A`, `r`/`R`, arrow keys, tab navigation, and compact tabs `1`–`4`; some of these are omitted from older help text.

### `dg serve` port 4747 conflict or dashboard not actually running

**Symptom** — The dashboard cannot be reached, or another process already owns the port. In some failures the command may still exit 0.

**Root cause** — `dg serve` binds loopback only, and bind failure is a fatal error. Because of the v2 fatal-fallback caveat, non-`wrap` fatal errors can print `[dg] db fallback:` and exit 0.

**Verify**

```sh
lsof -nP -iTCP:4747 -sTCP:LISTEN 2>/dev/null || true
dg serve --port 4747
```

Capture stderr and look for fallback output. Do not assume success from the exit code alone.

**Fix**

1. Stop the old server or choose another explicit port.
2. Confirm the process is listening before reporting success.
3. Treat fallback output as failure even when exit status is 0.

### Cloudflare Access 401/403

**Symptom** — The local dashboard works, but the Access-protected route returns 401 or 403.

**Root cause** — JWT validation can fail because the audience does not match, the email constraint does not match, the token is expired/not yet valid, issuer/team configuration is wrong, or the machine clock is skewed. Loopback bypass can make local testing succeed while remote access still fails.

**Verify**

- Compare `DGATE_CF_ACCESS_TEAM`, `DGATE_CF_ACCESS_AUD`, and `DGATE_CF_ACCESS_EMAIL` or the equivalent CLI flags. Do not print secrets publicly.
- Check system clock synchronization.
- Test loopback separately from the protected public origin.

**Fix**

1. Correct the Access team/audience/email configuration. CLI flags win over environment variables.
2. Repair clock skew.
3. Re-authenticate through Access so a fresh JWT is issued.
4. Keep loopback-only binding in mind when interpreting results: direct local success is not proof public protection is correct.

### `dgate-gui` cannot interrupt workers because `hc` is not on PATH

**Symptom** — GUI worker interruption fails even though CLI `dg send`/`dg reap` can use a custom hc path.

**Root cause** — The GUI hardcodes the executable name `hc`. Unlike the CLI paths, it does not honor `HC_BIN`.

**Verify**

```sh
command -v hc || true
```

**Fix**

1. Put `hc` on `PATH` in the environment that launches the GUI.
2. Restart the GUI after changing PATH.
3. Use CLI `dg reap` or `dg send` as a fallback when GUI control is unavailable.

## SQLite and flag-parsing gotchas FAQ

### `--json=true` silently disables JSON

**Symptom** — You requested JSON but received human output.

**Root cause** — Boolean parser behavior accepts `--json` or `--json=1`. The literal value `true` does not enable the flag.

**Verify** — Inspect whether output starts with `{` or `[`.

**Fix**

```sh
dg stats --days 7 --json
# or
dg stats --days 7 --json=1
```

Never use `--json=true` in automation.

### `--no-hc`, `--skip-explore`, or `--with-explore` behave strangely at the end of a command

**Symptom** — As the final token, one of these flags can produce a missing-value usage error; followed by a bare word, the flag may silently become false.

**Root cause** — These three boolean flags are absent from the parser's boolean-flag table even though their commands use them as booleans.

**Verify** — Re-run with explicit `=1` or place arguments so the boolean is not trailing, then compare behavior in a dry run.

**Fix** — Prefer explicit value form where accepted:

```sh
dg pipeline init ... --skip-explore=1
dg pipeline init ... --with-explore=1
dg settle-orphans --no-hc=1
```

If a command rejects that form, avoid trailing placement and validate with `--dry-run` where available.

### `dg todo-location` reports an unexpected positional argument

**Symptom** — Placing `show`, `clear`, or a spec immediately after `dg todo-location` (before `--`) exits `2` with an unexpected-positional-argument usage error.

**Root cause** — Unlike the two-stage command families, `todo-location` reads its mode/spec from tokens after `--` (`args.rest`). A bare positional token before `--` is rejected by the shared parser.

**Verify / Fix**

```sh
dg todo-location --repo /path/to/repo
dg todo-location --repo /path/to/repo -- show
dg todo-location --repo /path/to/repo -- "docs/roadmap.md"
dg todo-location --repo /path/to/repo -- clear
```

Use the first form to inspect the current registration. Put the spec or explicit `show`/`clear` mode only after `--`.

### Unknown flags are silently ignored

**Symptom** — A typo such as a misspelled `--stall-ms` variant does not fail, but the intended behavior does not happen.

**Root cause** — The generic parser stores unknown flags and most commands ignore them. Only `setup` and `dispatch` whitelist accepted keys strictly.

**Verify** — Compare argv with the authoritative flags in [CLI Reference](./cli-reference.md), then inspect output for the intended effect.

**Fix**

1. Correct the spelling exactly.
2. Use `--dry-run` for dispatch/pipeline experiments.
3. In automation, treat missing expected output as failure even when exit status is 0.
4. Prefer explicit whitelisted commands when testing new invocation shapes.

### Does `--dry-run` write to the database?

**Symptom** — You need to test planning without contaminating production telemetry.

**Root cause / guarantee** — Dry-run planning is designed around an in-memory (`:memory:`) guarantee for the tested path: plan evaluation must not persist production state.

**Verify** — Run the same dry run twice and compare persistent stats before/after.

**Fix** — Use `--dry-run` for validation, but still inspect output. A dry run validates inputs and plan feasibility; it does not prove a real worker can complete.

## 1-minute zero-secret diagnostic bundle

Run this from the affected repository. It avoids secret values and personal environment dumps. Review output before pasting it into an issue.

```sh
{
  printf '## date\n'; date -u '+%Y-%m-%dT%H:%M:%SZ'
  printf '\n## repo\n'; git rev-parse --show-toplevel 2>&1
  printf '\n## git head\n'; git log -1 --format='%h %cI %s' 2>&1
  printf '\n## worktrees\n'; git worktree list 2>&1
  printf '\n## dg path/version-ish\n'; command -v dg 2>&1 || true
  DG_BIN="$(command -v dg 2>/dev/null || true)"
  if [ -n "$DG_BIN" ]; then
    (stat -f 'dg mtime: %Sm %N' "$DG_BIN" 2>/dev/null || stat -c 'dg mtime: %y %n' "$DG_BIN" 2>/dev/null) 2>&1
  fi
  printf '\n## setup check\n'; dg setup --check --json 2>&1
  printf '\n## dispatch mode\n'; dg dispatch-mode 2>&1
  printf '\n## stats 7d\n'; dg stats --days 7 --json 2>&1
  printf '\n## relevant env presence only\n'
  for v in \
    DGATE_DB_PATH DECISION_API DECISION_API_BASE_URL DECISION_API_MODEL \
    HERDR_ROLE HERDR_ROSTER_PATH DGATE_MAX_WORKTREES DGATE_MAX_SUBLEADS \
    HC_BIN PI_BIN DEVIN_BIN AGY_BIN CLAUDE_BIN CODEX_BIN \
    HERDR_CODER_MODEL HERDR_VERIFIER_MODEL HERDR_EXPLORE_MODEL HERDR_MODEL \
    PI_CODING_AGENT_DIR DG_REPO; do
    if [ -n "${!v:-}" ]; then printf '%s=set\n' "$v"; else printf '%s=unset\n' "$v"; fi
  done
} > dgate-diagnostic.txt 2>&1
printf 'wrote dgate-diagnostic.txt — review before sharing\n'
```

This bundle intentionally prints **presence only** for environment variables. Before sharing, redact any local paths that identify a person or private machine and remove any accidental embedded log secrets.

## Escalation rule

Stop and preserve evidence when:

- exit 3 appears: verification or pipeline escalation is fail-closed;
- exit 4 appears: a destructive worktree operation is blocked;
- stderr contains `[dg] db fallback:` even though exit status is 0;
- a verdict, checkpoint, or pipeline state file may have been hand-edited.

Do not retry destructively in a loop. Capture the diagnostic bundle, freeze the affected worktree, and repair the root cause first.
