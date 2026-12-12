//! `dg wrap` — 자식 프로세스 래핑 + 생존 리스 하트비트 + 스톨/타임아웃 워치독
//! (dg.ts cmdWrap 대응).
//!
//! - 자식을 `setsid()`로 자체 프로세스 그룹 리더로 띄워 stall/timeout 킬이
//!   자식의 자식까지 프로세스 그룹 전체(`kill(-pgid)`)를 한 번에 끝낸다.
//! - SIGTERM → grace → SIGKILL 2단 킬, 생존 리스 하트비트(자식이 살아 있으면
//!   출력 유무와 무관하게 heartbeat_ms마다 `touch_fork`), redact된 마지막 20줄 테일 캡처, 첫 비공백 stdout 줄
//!   `"rerouted"` 검출, AND 게이트 산출물 검사, `commit_wrap_outcome` 단일 Tx 커밋.
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI64};
use std::sync::{Arc, Mutex};

#[cfg(unix)]
use std::os::unix::process::CommandExt;
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;

use serde_json::{json, Map, Value};

use crate::args::{optional_flag, parse_int_flag, require_flag, ParsedArgs};
use crate::commands::record::parse_source;
use crate::util::prelude::*;
use dgate_core::engine::{
    self, ClassifyFailureInput, CommitWrapInput, FailureCause, ForkIntervalArgs,
    ForkIntervalPhase, IssueForkInput, RecordInput,
};
use dgate_core::redact::{build_sanitized_child_env, redact_secrets};
use dgate_core::usage::{self, UsageCli};

/// TS `SIGNAL_EXIT_OFFSET` — 시그널 종료 시 exit code 매핑(Unix 전용 신호 상수).
#[cfg(unix)]
fn signal_exit_offset(signal: i32) -> i32 {
    match signal {
        libc::SIGHUP => 1,
        libc::SIGINT => 2,
        libc::SIGQUIT => 3,
        libc::SIGABRT => 6,
        libc::SIGKILL => 9,
        libc::SIGTERM => 15,
        _ => 0,
    }
}

#[cfg(unix)]
fn signal_name(signal: i32) -> Option<&'static str> {
    match signal {
        libc::SIGHUP => Some("SIGHUP"),
        libc::SIGINT => Some("SIGINT"),
        libc::SIGQUIT => Some("SIGQUIT"),
        libc::SIGABRT => Some("SIGABRT"),
        libc::SIGKILL => Some("SIGKILL"),
        libc::SIGTERM => Some("SIGTERM"),
        _ => None,
    }
}

/// Windows엔 유닉스 시그널이 없다 — 종료 원인은 exit code로만 구분된다.
#[cfg(windows)]
fn signal_exit_offset(_exit_code: i32) -> i32 {
    0
}

#[cfg(windows)]
fn signal_name(_exit_code: i32) -> Option<&'static str> {
    None
}

/// 스트림 공유 상태 — 두 스트림이 하나의 테일 버퍼에 라인을 누적한다(TS `ingest`).
#[derive(Default)]
struct CaptureState {
    /// 테일 라인(마지막 20줄, redact 적용)
    tail: Mutex<Vec<String>>,
    /// 부분 라인 버퍼(stdout+stderr 공유 — TS 단일 pendingLine 패리티)
    pending: Mutex<String>,
    /// stdout 첫 비공백 줄 스캔 누적 버퍼
    stdout_scan: Mutex<String>,
    first_non_blank: Mutex<Option<String>>,
    stdout_non_empty: AtomicBool,
    last_output_ms: AtomicI64,
    stalled: AtomicBool,
    timed_out: AtomicBool,
    kill_sent: AtomicBool,
    settled: AtomicBool,
    spawn_error: Mutex<Option<String>>,
}

impl CaptureState {
    fn push_line(&self, line: String) {
        let mut tail = self.tail.lock().unwrap();
        tail.push(redact_secrets(&line));
        if tail.len() > 20 {
            tail.remove(0);
        }
    }

    /// TS `ingest` — 개행 단위 분할, 마지막 조각은 pending으로.
    fn ingest(&self, text: &str) {
        let mut pending = self.pending.lock().unwrap();
        let combined = format!("{}{}", pending, text);
        let mut parts = combined.split('\n').collect::<Vec<&str>>();
        pending.clear();
        let last = parts.pop().unwrap_or("");
        *pending = last.to_string();
        drop(pending);
        for l in parts {
            self.push_line(l.to_string());
        }
    }
}

/// Windows 프로세스 트리 강제 종료 — `taskkill /T /F`가 자식의 자식(손자)까지
/// 한 번에 끝낸다. Unix의 `kill(-pgid, SIGKILL)` 그룹 킬에 대응하는 유일한
/// 신뢰 가능한 네이티브 수단(별도 크레이트 0, System32 기본 내장).
#[cfg(windows)]
fn kill_process_tree_hard(pid: u32) {
    let _ = Command::new("taskkill")
        .args(["/PID", &pid.to_string(), "/T", "/F"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// 워치독 + 판스루 리더를 구동하고 자식 종료를 기다린다.
/// Unix 프로세스 그룹(`pgid`) 전체의 누적 CPU 시간(ms)을 `ps -o cputime= -g <pgid>`로 읽는다.
/// 스톨 임계 도달 시에만 1회 호출되므로 평시 오버헤드 0. 파싱·실행 실패 시 `None`(기존 킬 유지).
#[cfg(unix)]
fn parse_ps_cputime_ms(s: &str) -> Option<u64> {
    let t = s.trim();
    if t.is_empty() {
        return None;
    }
    let (days, rest) = match t.split_once('-') {
        Some((d, r)) => (d.trim().parse::<u64>().ok()?, r),
        None => (0u64, t),
    };
    let parts: Vec<&str> = rest.split(':').collect();
    let (hours, mins, secs_f): (u64, u64, f64) = match parts.len() {
        2 => (0, parts[0].trim().parse().ok()?, parts[1].trim().parse().ok()?),
        3 => (
            parts[0].trim().parse().ok()?,
            parts[1].trim().parse().ok()?,
            parts[2].trim().parse().ok()?,
        ),
        _ => return None,
    };
    let total_secs = (days * 86_400 + hours * 3_600 + mins * 60) as f64 + secs_f;
    if !total_secs.is_finite() || total_secs < 0.0 {
        return None;
    }
    Some((total_secs * 1000.0).round() as u64)
}

#[cfg(unix)]
fn pgid_cpu_time_ms(pgid: u32) -> Option<u64> {
    let out = Command::new("ps")
        .args(["-o", "cputime=", "-g", &pgid.to_string()])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut sum = 0u64;
    let mut seen = false;
    for line in text.lines() {
        if let Some(ms) = parse_ps_cputime_ms(line) {
            sum = sum.saturating_add(ms);
            seen = true;
        }
    }
    seen.then_some(sum)
}

#[cfg(not(unix))]
fn pgid_cpu_time_ms(_pgid: u32) -> Option<u64> {
    None
}

/// 스톨 오탐 방어: 무출력 상태라도 프로세스 그룹이 최근 구간에서 ≥500ms CPU를 소비했다면
/// 버퍼링/긴 추론/빌드로 보고 최대 2회까지 스톨 창을 유예한다(하드 상한 `max_ms`는 항상 유지).
const STALL_CPU_GUARD_MIN_MS: i64 = 5_000;
const STALL_CPU_ACTIVE_DELTA_MS: u64 = 500;
const STALL_CPU_MAX_EXTENSIONS: u32 = 2;

/// bare 알려진 워커 CLI 이름(`pi`·`devin`·`agy`·`claude`)은 비로그인 셸에서 PATH 누락
/// (`sh: exec: pi: not found`)을 막기 위해 `roster::resolve_worker_bin`으로 사전 해석한다.
fn resolve_command0(cmd0: &str) -> String {
    if cmd0.contains('/') || cmd0.contains('\\') {
        return cmd0.to_string();
    }
    match dgate_core::roster::WorkerCliKind::parse(cmd0) {
        Some(kind) if kind != dgate_core::roster::WorkerCliKind::Custom => {
            dgate_core::roster::resolve_worker_bin(kind, None)
        }
        _ => cmd0.to_string(),
    }
}

struct WrapRunResult {
    exit_code: Option<i64>,
    signal: Option<i32>,
    spawn_error: Option<String>,
    duration_ms: i64,
    stalled: bool,
    timed_out: bool,
    stdout_non_empty: bool,
    first_non_blank_line: Option<String>,
    tail_lines: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StallAction {
    Kill,
    Warn,
}

fn parse_stall_action(args: &ParsedArgs) -> Result<StallAction, DgError> {
    let raw = optional_flag(args, "stall-action")
        .or_else(|| std::env::var("DGATE_STALL_ACTION").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "kill".to_string());
    match raw.trim().to_ascii_lowercase().as_str() {
        "kill" => Ok(StallAction::Kill),
        "warn" => Ok(StallAction::Warn),
        other => Err(DgError::Usage(crate::args::UsageError(format!(
            "invalid --stall-action \"{other}\" (expected kill|warn)"
        )))),
    }
}

fn default_stall_ms() -> i64 {
    std::env::var("DGATE_STALL_MS")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .filter(|&v| v >= 0)
        .unwrap_or(300_000)
}

/// `--retry <n>`(기본 1, env `DGATE_WRAP_RETRY`) — 재시도 대상 원인의 실패 시 몇 번까지 다시 돌리는가.
/// 재시도 사이에 `dg attempt`(attempt+1) 범프로 세대를 구분하고, 이전 시도는
/// `dg_wrap_retry` 표본(source=wrap, step=시도 번호)으로 남긴다. 폴백 fork·DB 없음이면 재시도하지 않는다.
fn parse_retry_flag(args: &ParsedArgs) -> Result<i64, DgError> {
    let def = std::env::var("DGATE_WRAP_RETRY")
        .ok()
        .and_then(|v| v.trim().parse::<i64>().ok())
        .unwrap_or(1);
    let n = parse_int_flag(args, "retry", def)?;
    if n < 0 || n > 5 {
        return Err(DgError::Usage(crate::args::UsageError(format!(
            "invalid --retry {n} (expected 0..=5)"
        ))));
    }
    Ok(n)
}

/// `--retry-causes a,b`(기본 `transient_network,no_result`, env `DGATE_WRAP_RETRY_CAUSES`) —
/// 재시도할 `FailureCause`. 스톨·타임아웃은 기본 제외(긴 작업을 그대로 두 번 죽이지 않는다).
fn parse_retry_causes(args: &ParsedArgs) -> Result<Vec<FailureCause>, DgError> {
    let raw = optional_flag(args, "retry-causes")
        .or_else(|| std::env::var("DGATE_WRAP_RETRY_CAUSES").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "transient_network,no_result".into());
    let mut out = Vec::new();
    for part in raw.split(',').map(str::trim).filter(|s| !s.is_empty()) {
        let c = engine::FailureCause::parse(part).ok_or_else(|| {
            DgError::Usage(crate::args::UsageError(format!(
                "invalid --retry-causes entry \"{part}\" (expected a FailureCause name)"
            )))
        })?;
        out.push(c);
    }
    Ok(out)
}

/// `--usage-source` — `auto`(기본, argv[0]·셸 래핑 판별) | `pi|devin|agy|claude|codex` | `none`(수집 끔).
/// 플래그가 없으면 env `DGATE_USAGE_SOURCE`를 본다.
type UsageSource = Option<Option<UsageCli>>;

fn parse_usage_source(args: &ParsedArgs) -> Result<UsageSource, DgError> {
    let raw = optional_flag(args, "usage-source")
        .or_else(|| std::env::var("DGATE_USAGE_SOURCE").ok().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| "auto".into());
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" | "" => Ok(None),
        "none" | "off" => Ok(Some(None)),
        other => UsageCli::parse(other)
            .map(|c| Some(Some(c)))
            .ok_or_else(|| {
                DgError::Usage(crate::args::UsageError(format!(
                    "invalid --usage-source \"{other}\" (expected auto|pi|devin|agy|claude|codex|none)"
                )))
            }),
    }
}

/// 자식 종료 뒤 사용량 수집 — 원천이 비동기 기록일 수 있어 비어 있으면 최대 3회 재시도.
/// 단가표는 기본 경로에서만 읽는다(없으면 토큰만 기록, cost_usd=None).
fn collect_usage_after_exit(cli: UsageCli, started_ms: i64, ended_ms: i64) -> Option<usage::UsageRecord> {
    let cwd = std::env::current_dir().ok()?;
    let win = usage::UsageWindow { cli, cwd: cwd.as_path(), started_ms, ended_ms: ended_ms.max(started_ms) };
    let mut totals = None;
    for attempt in 0..3 {
        if attempt > 0 {
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
        if let Some(t) = usage::collect_usage(&win) {
            totals = Some(t);
            break;
        }
    }
    let pricing = usage::PricingTable::load_default();
    totals.map(|t| usage::to_record(&t, pricing.as_ref()))
}

fn run_wrapped_child(
    command: &[String],
    env: Option<BTreeMap<String, String>>,
    stall_ms: i64,
    stall_action: StallAction,
    max_ms: i64,
    heartbeat_ms: i64,
    kill_grace_ms: i64,
    db: Option<Arc<Mutex<Option<rusqlite::Connection>>>>,
    fork_id: Option<String>,
    started_epoch_ms: i64,
    exec_attempt: Option<i64>,
) -> std::io::Result<WrapRunResult> {
    let started = std::time::Instant::now();
    let state = Arc::new(CaptureState {
        last_output_ms: AtomicI64::new(started_epoch_ms),
        ..Default::default()
    });

    let resolved_prog = resolve_command0(&command[0]);
    let mut cmd = Command::new(&resolved_prog);
    cmd.args(&command[1..])
        .stdin(Stdio::inherit())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    match &env {
        Some(e) => {
            cmd.env_clear();
            cmd.envs(e.iter());
        }
        None => {}
    }
    // Unix: 자체 프로세스 그룹 리더 — kill(-pgid)가 트리 전체(자식의 자식까지)를 끝낸다.
    // brief 계약상 setsid 대신 setpgid(0,0)을 쓴다: macOS fork 자식에서 setsid는
    // EINVAL을 내고 후속 setpgid 폴백까지 오염시켜 스폰 전체가 실패한다(실측).
    // Windows: 프로세스 그룹 개념이 없어 그냥 스폰한다(킬은 taskkill /T가 트리 단위로 처리).
    #[cfg(unix)]
    unsafe {
        cmd.pre_exec(|| {
            if libc::setpgid(0, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = cmd.spawn()?;
    let child_pid = child.id();
    state
        .last_output_ms
        .store(started_epoch_ms, std::sync::atomic::Ordering::SeqCst);

    // PB-1 §3.2: 스폰 직후 `exec` 구간 개시(fallback fork·DB 무연결 시 생략)
    if let (Some(dbm), Some(fk), Some(att)) = (&db, &fork_id, exec_attempt) {
        if let Ok(mut guard) = dbm.lock() {
            if let Some(conn) = guard.as_mut() {
                let _ = engine::record_fork_interval_start(
                    conn,
                    &ForkIntervalArgs {
                        fork_id: fk,
                        attempt: att,
                        phase: ForkIntervalPhase::Exec,
                        now_ms: crate::util::now_ms(),
                    },
                );
            }
        }
    }

    // 리더 스레드 — stdout/stderr 패스스루 + 캡처
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    fn spawn_reader<R: Read + Send + 'static>(stream: Option<R>, is_stdout: bool, st: Arc<CaptureState>) -> std::thread::JoinHandle<()> {
        std::thread::spawn(move || {
            let Some(mut stream) = stream else { return };
            let mut buf = [0u8; 8192];
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let text = String::from_utf8_lossy(&buf[..n]).into_owned();
                        st.last_output_ms
                            .store(crate::util::now_ms(), std::sync::atomic::Ordering::SeqCst);
                        if is_stdout {
                            let mut so = std::io::stdout().lock();
                            let _ = so.write_all(text.as_bytes());
                            let _ = so.flush();
                            if !st.stdout_non_empty.load(std::sync::atomic::Ordering::SeqCst)
                                && text.chars().any(|c| !c.is_whitespace())
                            {
                                st.stdout_non_empty
                                    .store(true, std::sync::atomic::Ordering::SeqCst);
                            }
                            // 첫 비공백 줄 검출(TS stdoutScanBuf 로직)
                            {
                                let mut scan = st.stdout_scan.lock().unwrap();
                                let already = st.first_non_blank.lock().unwrap().is_some();
                                if !already {
                                    *scan += &text;
                                    for l in scan.split('\n') {
                                        if !l.trim().is_empty() {
                                            *st.first_non_blank.lock().unwrap() = Some(l.trim().to_string());
                                            break;
                                        }
                                    }
                                }
                            }
                        } else {
                            let mut se = std::io::stderr().lock();
                            let _ = se.write_all(text.as_bytes());
                            let _ = se.flush();
                        }
                        st.ingest(&text);
                    }
                }
            }
        })
    }
    let t_out = spawn_reader(stdout, true, Arc::clone(&state));
    let t_err = spawn_reader(stderr, false, Arc::clone(&state));

    // 워치독 스레드 — stall/timeout 킬 + 생존 리스 하트비트
    let tick_ms = if stall_ms > 0 {
        (stall_ms / 4).clamp(10, 1000)
    } else {
        1000
    } as u64;
    let wd_state = Arc::clone(&state);
    let wd_db = db.clone();
    let wd_fork = fork_id.clone();
    let watchdog = std::thread::spawn(move || {
        let mut last_touch_ms = 0i64;
        let mut stall_warned = false;
        let mut cpu_baseline_ms: Option<u64> = None;
        let mut cpu_baseline_for_output: i64 = -1;
        let mut cpu_extensions: u32 = 0;
        loop {
            if wd_state.settled.load(std::sync::atomic::Ordering::SeqCst) {
                return;
            }
            if wd_state.kill_sent.load(std::sync::atomic::Ordering::SeqCst) {
                // 킬 개시 — grace 후 SIGKILL 확정 킬(Unix).
                // Windows: taskkill /T /F는 이미 즉시 강제 종료라 grace 재킬이 불필요(멱등).
                #[cfg(unix)]
                {
                    std::thread::sleep(std::time::Duration::from_millis(kill_grace_ms.max(0) as u64));
                    if !wd_state.settled.load(std::sync::atomic::Ordering::SeqCst) {
                        let pid = child_pid as i32;
                        unsafe {
                            libc::kill(-pid, libc::SIGKILL);
                            libc::kill(pid, libc::SIGKILL);
                        }
                    }
                }
                return;
            }
            let now = crate::util::now_ms();
            let last_output = wd_state.last_output_ms.load(std::sync::atomic::Ordering::SeqCst);
            if last_output != cpu_baseline_for_output {
                cpu_baseline_for_output = last_output;
                cpu_baseline_ms = None;
                cpu_extensions = 0;
            }
            let silent_ms = now - last_output;
            // 무출력 절반 시점에 프로세스 그룹 CPU 기준선 1회 채집(평시 오버헤드 0)
            if stall_ms >= STALL_CPU_GUARD_MIN_MS
                && stall_action == StallAction::Kill
                && silent_ms >= stall_ms / 2
                && cpu_baseline_ms.is_none()
            {
                cpu_baseline_ms = pgid_cpu_time_ms(child_pid);
            }
            if stall_ms > 0 && silent_ms >= stall_ms {
                match stall_action {
                    StallAction::Kill => {
                        if stall_ms >= STALL_CPU_GUARD_MIN_MS
                            && cpu_extensions < STALL_CPU_MAX_EXTENSIONS
                        {
                            if let (Some(prev_cpu), Some(cur_cpu)) =
                                (cpu_baseline_ms, pgid_cpu_time_ms(child_pid))
                            {
                                let delta = cur_cpu.saturating_sub(prev_cpu);
                                if delta >= STALL_CPU_ACTIVE_DELTA_MS {
                                    cpu_extensions += 1;
                                    cpu_baseline_ms = Some(cur_cpu);
                                    cpu_baseline_for_output = now;
                                    wd_state
                                        .last_output_ms
                                        .store(now, std::sync::atomic::Ordering::SeqCst);
                                    crate::util::eprint_line(&format!(
                                        "[dg wrap] silent for {stall_ms}ms but process group active (cpu +{delta}ms) — extending stall window ({cpu_extensions}/{STALL_CPU_MAX_EXTENSIONS})"
                                    ));
                                    std::thread::sleep(std::time::Duration::from_millis(tick_ms));
                                    continue;
                                }
                            }
                        }
                        wd_state.stalled.store(true, std::sync::atomic::Ordering::SeqCst);
                        wd_state.kill_sent.store(true, std::sync::atomic::Ordering::SeqCst);
                        #[cfg(unix)]
                        unsafe { libc::kill(-(child_pid as i32), libc::SIGTERM) };
                        #[cfg(windows)]
                        kill_process_tree_hard(child_pid);
                        continue;
                    }
                    StallAction::Warn => {
                        if !stall_warned {
                            stall_warned = true;
                            crate::util::eprint_line(&format!(
                                "[dg wrap] stall warning: no output for {stall_ms}ms (action=warn, process kept alive)"
                            ));
                        }
                    }
                }
            } else {
                stall_warned = false;
            }
            if max_ms > 0 && now - started_epoch_ms >= max_ms {
                wd_state.timed_out.store(true, std::sync::atomic::Ordering::SeqCst);
                wd_state.kill_sent.store(true, std::sync::atomic::Ordering::SeqCst);
                #[cfg(unix)]
                unsafe { libc::kill(-(child_pid as i32), libc::SIGTERM) };
                #[cfg(windows)]
                kill_process_tree_hard(child_pid);
                continue;
            }
            // 생존 리스(B1): 출력 유무와 무관하게 자식이 살아 있는 동안(위의
            // settled/kill_sent 게이트 통과 = 생존) heartbeat_ms 주기마다 무조건
            // touch_fork한다. 조용한 장기 실행(예: 939초)이 TTL 정산(settle_orphans
            // → abandoned/ttl)에 묻히는 것을 막는다. 스톨 판정은 위의
            // last_output_ms(progress 게이트) 기반으로 별개 유지.
            if heartbeat_ms > 0 && now - last_touch_ms >= heartbeat_ms {
                if let (Some(dbm), Some(fk)) = (&wd_db, &wd_fork) {
                    if let Ok(mut guard) = dbm.lock() {
                        if let Some(conn) = guard.as_mut() {
                            let _ = engine::touch_fork(conn, fk, None, crate::util::now_ms());
                        }
                    }
                }
                last_touch_ms = now;
            }
            std::thread::sleep(std::time::Duration::from_millis(tick_ms));
        }
    });

    let status = child.wait()?;
    // brief 계약(Windows): taskkill 트리 킬 후 child.kill() 백업 — 이미 종료 시 no-op
    #[cfg(windows)]
    {
        let _ = child.kill();
    }
    state
        .settled
        .store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = t_out.join();
    let _ = t_err.join();
    let _ = watchdog.join();

    // 잔여 pending 라인 flush
    {
        let mut pending = state.pending.lock().unwrap();
        if !pending.is_empty() {
            let rest = pending.clone();
            pending.clear();
            drop(pending);
            state.push_line(rest);
        }
    }

    // Windows엔 시그널 개념이 없다 — signal은 항상 None(원인은 exit code로 구분).
    #[cfg(unix)]
    let signal = status.signal();
    #[cfg(not(unix))]
    let signal: Option<i32> = None;
    let result = WrapRunResult {
        exit_code: status.code().map(|c| c as i64),
        signal,
        spawn_error: state.spawn_error.lock().unwrap().take(),
        duration_ms: started.elapsed().as_millis() as i64,
        stalled: state.stalled.load(std::sync::atomic::Ordering::SeqCst),
        timed_out: state.timed_out.load(std::sync::atomic::Ordering::SeqCst),
        stdout_non_empty: state
            .stdout_non_empty
            .load(std::sync::atomic::Ordering::SeqCst),
        first_non_blank_line: state
            .first_non_blank
            .lock()
            .unwrap()
            .take(),
        tail_lines: state.tail.lock().unwrap().clone(),
    };
    Ok(result)
}

fn stat_size_or_null(p: &str) -> Option<u64> {
    std::fs::metadata(p).map(|m| m.len()).ok()
}

/// `dg wrap` 자식 워커(손자 프로세스)로 전파할 fork 컨텍스트 env를 조립한다.
/// fork 미지정(`None`·빈 문자열) 또는 폴백(`fk_fallback_` 접두)이면 빈 맵을 반환해
/// 기존 워크플로우 env를 건드리지 않는다. `conversation_id`가 비어 있지 않으면
/// `HERDR_CONVERSATION`도 함께 전파한다(TS `dg.ts::forkContextEnv` 미러).
pub(crate) fn fork_context_env(
    fork_id: Option<&str>,
    conversation_id: Option<&str>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let Some(fk) = fork_id.filter(|s| !s.is_empty() && !s.starts_with("fk_fallback_")) else {
        return out;
    };
    out.insert("HERDR_FORK_ID".to_string(), fk.to_string());
    if let Some(conv) = conversation_id.filter(|s| !s.is_empty()) {
        out.insert("HERDR_CONVERSATION".to_string(), conv.to_string());
    }
    out
}

/// Phase 1 귀속 메타데이터 — `--role`/`--label`/`--parent-fork` + 수집된 `cli`/`model`.
#[derive(Debug, Clone, Default)]
struct WrapAttribution {
    role: Option<String>,
    label: Option<String>,
    parent_fork_id: Option<String>,
    cli: Option<String>,
    model: Option<String>,
}

impl WrapAttribution {
    fn to_metadata_map(&self) -> Map<String, Value> {
        let mut m = Map::new();
        if let Some(r) = self.role.as_deref().filter(|s| !s.is_empty()) {
            m.insert("role".into(), json!(r));
        }
        if let Some(l) = self.label.as_deref().filter(|s| !s.is_empty()) {
            m.insert("label".into(), json!(l));
        }
        if let Some(p) = self.parent_fork_id.as_deref().filter(|s| !s.is_empty()) {
            m.insert("parent_fork_id".into(), json!(p));
        }
        if let Some(c) = self.cli.as_deref().filter(|s| !s.is_empty()) {
            m.insert("cli".into(), json!(c));
        }
        if let Some(md) = self.model.as_deref().filter(|s| !s.is_empty()) {
            m.insert("model".into(), json!(md));
        }
        m
    }
}

fn accumulate_usage(
    usage_acc: &mut Option<dgate_core::usage::UsageRecord>,
    delta: Option<&dgate_core::usage::UsageRecord>,
) {
    let Some(u) = delta else {
        return;
    };
    *usage_acc = Some(match usage_acc.take() {
        None => u.clone(),
        Some(mut acc) => {
            acc.input_tokens += u.input_tokens;
            acc.output_tokens += u.output_tokens;
            acc.cache_read_tokens += u.cache_read_tokens;
            acc.cache_write_tokens += u.cache_write_tokens;
            acc.calls += u.calls;
            if u.cli.is_some() {
                acc.cli = u.cli;
            }
            if u.model.is_some() {
                acc.model = u.model.clone();
            }
            acc.cost_usd = match (acc.cost_usd, u.cost_usd) {
                (Some(a), Some(b)) => Some(a + b),
                _ => None,
            };
            if acc.cost_status == "reported" && u.cost_status != "reported" {
                acc.cost_status = u.cost_status;
            }
            acc
        }
    });
}

struct WrapAttemptOutcome {
    run: WrapRunResult,
    cause: FailureCause,
    outcome: &'static str,
    ok: bool,
    attempt_idx: i64,
    exec_attempt: Option<i64>,
    /// 전체 시도 합산(JSON 요약 출력용).
    usage_acc: Option<dgate_core::usage::UsageRecord>,
    /// 마지막 시도의 순증분(`commit_wrap_outcome` DB 커밋 전용 — 재시도 이중 집계 방지).
    final_usage_delta: Option<dgate_core::usage::UsageRecord>,
}

#[allow(clippy::too_many_arguments)]
fn execute_wrap_retry_loop<F>(
    db_holder: &Arc<Mutex<Option<rusqlite::Connection>>>,
    identity: &dgate_core::db::ProjectIdentity,
    route: engine::RouteId,
    tool_class: &str,
    source: engine::EventSource,
    effective_fork: &str,
    command: &[String],
    require_stdout: bool,
    require_artifact: Option<&str>,
    require_nonempty: bool,
    retry_max: i64,
    retry_causes: &[FailureCause],
    initial_exec_attempt: Option<i64>,
    mut run_once: F,
) -> WrapAttemptOutcome
where
    F: FnMut(i64, Option<i64>) -> (WrapRunResult, Option<dgate_core::usage::UsageRecord>),
{
    let mut usage_acc: Option<dgate_core::usage::UsageRecord> = None;
    let mut exec_attempt = initial_exec_attempt;
    let mut attempt_idx: i64 = 0;
    loop {
        let (run, usage_rec) = run_once(attempt_idx, exec_attempt);
        accumulate_usage(&mut usage_acc, usage_rec.as_ref());

        // ---------- AND 게이트 출력 계약(§2.5): clean exit에서만 계약 평가 ----------
        let clean_exit =
            run.exit_code == Some(0) && !run.stalled && !run.timed_out && run.spawn_error.is_none();
        let mut contract_ok = true;
        let mut no_result = false;
        let mut artifact_missing = false;
        let mut rerouted = false;
        if require_stdout && clean_exit && run.first_non_blank_line.as_deref() == Some("rerouted") {
            rerouted = true; // 워커의 리드 승격 신호 — 표본·실패 모두 아님
        }
        if require_stdout && clean_exit && !rerouted && !run.stdout_non_empty {
            contract_ok = false;
            no_result = true;
        }
        if let Some(art) = require_artifact {
            if clean_exit && !rerouted {
                match stat_size_or_null(art) {
                    None => {
                        contract_ok = false;
                        artifact_missing = true;
                    }
                    Some(size) if require_nonempty && size == 0 => {
                        contract_ok = false;
                        artifact_missing = true;
                    }
                    _ => {}
                }
            }
        }
        let ok = clean_exit && contract_ok && !rerouted;

        let tail_join = run.tail_lines.join("\n");
        let mut cause = engine::classify_failure(&ClassifyFailureInput {
            ok: Some(ok),
            exit_code: run.exit_code,
            signal: run.signal.and_then(signal_name),
            stalled: run.stalled,
            timed_out: run.timed_out,
            artifact_missing,
            no_result,
            gate_fail: false,
            error_text: run.spawn_error.as_deref().or(Some(tail_join.as_str())),
        });
        // 외인성 정상 중단(SIGINT/SIGTERM, 스톨 킬 제외)은 rerouted로 분리
        let mut outcome: &'static str = if rerouted {
            "rerouted"
        } else if ok {
            "ok"
        } else {
            "fail"
        };
        if !rerouted && cause == FailureCause::Interrupted {
            outcome = "rerouted";
        }
        if rerouted && cause != FailureCause::Interrupted {
            cause = FailureCause::Interrupted;
        }

        // ---------- 재시도 판정: 대상 원인이고 남은 예산이 있으면 attempt 범프 뒤 재실행 ----------
        let retryable = outcome == "fail"
            && run.spawn_error.is_none()
            && retry_causes.contains(&cause)
            && attempt_idx < retry_max;
        if !retryable {
            return WrapAttemptOutcome {
                run,
                cause,
                outcome,
                ok,
                attempt_idx,
                exec_attempt,
                usage_acc,
                final_usage_delta: usage_rec,
            };
        }
        // bump_fork_attempt를 먼저 수행해 폴백/닫힌 fork에서 dg_wrap_retry가 중복 기록되지 않게 보장한다.
        let bumped = {
            let mut guard = db_holder.lock().unwrap();
            match guard.as_mut() {
                Some(db) => match engine::bump_fork_attempt(db, effective_fork, false, None) {
                    Ok(b) => {
                        let sample = engine::record_tool_outcome(
                            db,
                            &RecordInput {
                                project_id: &identity.project_id,
                                project_label: &identity.project_label,
                                route,
                                tool_class,
                                tool_name: "dg_wrap_retry",
                                ok: false,
                                weight: Some(1.0),
                                source: Some(source),
                                fork_id: Some(effective_fork),
                                command_line: Some(&command.join(" ")),
                                cause: Some(cause),
                                error_snippet: Some(tail_join.as_str()),
                                step: Some(attempt_idx + 1),
                                input_tokens: usage_rec.as_ref().map(|u| u.input_tokens),
                                output_tokens: usage_rec.as_ref().map(|u| u.output_tokens),
                                cache_read_tokens: usage_rec.as_ref().map(|u| u.cache_read_tokens),
                                cache_write_tokens: usage_rec.as_ref().map(|u| u.cache_write_tokens),
                                cost_usd: usage_rec.as_ref().and_then(|u| u.cost_usd),
                                cost_status: usage_rec.as_ref().and_then(|u| {
                                    dgate_core::roster::CostStatus::parse(u.cost_status)
                                }),
                                ..Default::default()
                            },
                        );
                        if let Err(e) = sample {
                            crate::util::eprint_line(&format!(
                                "[dg wrap] retry sample not recorded: {e}"
                            ));
                        }
                        Ok(b)
                    }
                    Err(e) => Err(e),
                },
                None => Err("no db".to_string()),
            }
        };
        match bumped {
            Ok((_, gen, att)) => {
                attempt_idx += 1;
                exec_attempt = Some(att);
                crate::util::eprint_line(&format!(
                    "[dg wrap] attempt {} failed ({}) → retry {} of {} (gen={gen} attempt={att})",
                    attempt_idx,
                    cause.as_str(),
                    attempt_idx,
                    retry_max
                ));
            }
            Err(e) => {
                // 폴백 fork·DB 없음·fork 비활성 — 재시도 없이 현재 시도 순증분으로 커밋한다
                crate::util::eprint_line(&format!("[dg wrap] retry skipped: {e}"));
                return WrapAttemptOutcome {
                    run,
                    cause,
                    outcome,
                    ok,
                    attempt_idx,
                    exec_attempt,
                    usage_acc,
                    final_usage_delta: usage_rec,
                };
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn commit_wrap_final(
    db_holder: &Arc<Mutex<Option<rusqlite::Connection>>>,
    is_fallback_fork: bool,
    effective_fork: &str,
    identity: &dgate_core::db::ProjectIdentity,
    route: engine::RouteId,
    tool_class: &str,
    source: engine::EventSource,
    command: &[String],
    expected_gen: Option<i64>,
    expected_attempt: Option<i64>,
    attempt_outcome: &WrapAttemptOutcome,
    commit_metadata: Option<&Map<String, Value>>,
) -> (bool, bool, bool, Option<String>) {
    let mut committed = false;
    let mut recorded = false;
    let mut closed = false;
    let mut reject_reason: Option<String> = None;
    let tail_join = attempt_outcome.run.tail_lines.join("\n");
    // DB 행에는 마지막 시도의 순증분만 저장(이전 시도는 dg_wrap_retry에 이미 기록됨)
    let delta = attempt_outcome.final_usage_delta.as_ref();

    let mut guard = db_holder.lock().unwrap();
    if let Some(db) = guard.as_mut() {
        let commit_res = (|| -> Result<dgate_core::engine::CommitWrapResult, String> {
            if !is_fallback_fork {
                engine::commit_wrap_outcome(
                    db,
                    &CommitWrapInput {
                        fork_id: effective_fork,
                        tool_name: Some("dg_wrap"),
                        ok: attempt_outcome.ok,
                        outcome: attempt_outcome.outcome,
                        cause: attempt_outcome.cause,
                        exit_code: attempt_outcome.run.exit_code,
                        signal: attempt_outcome.run.signal.and_then(signal_name),
                        error_snippet: attempt_outcome
                            .run
                            .spawn_error
                            .as_deref()
                            .or(Some(tail_join.as_str())),
                        command_line: Some(&command.join(" ")),
                        source: Some(source),
                        expected_gen,
                        expected_attempt: if attempt_outcome.attempt_idx > 0 {
                            attempt_outcome.exec_attempt
                        } else {
                            expected_attempt
                        },
                        input_tokens: delta.map(|u| u.input_tokens),
                        output_tokens: delta.map(|u| u.output_tokens),
                        cache_read_tokens: delta.map(|u| u.cache_read_tokens),
                        cache_write_tokens: delta.map(|u| u.cache_write_tokens),
                        cost_usd: delta.and_then(|u| u.cost_usd),
                        cost_status: delta
                            .and_then(|u| dgate_core::roster::CostStatus::parse(u.cost_status)),
                        metadata: commit_metadata,
                        ..Default::default()
                    },
                )
            } else {
                // fork 미발행 폴백 — 표본만 기록(구 동작 호환)
                let res = engine::record_tool_outcome(
                    db,
                    &RecordInput {
                        project_id: &identity.project_id,
                        project_label: &identity.project_label,
                        route,
                        tool_class,
                        tool_name: "dg_wrap",
                        ok: attempt_outcome.ok,
                        weight: Some(1.0),
                        conversation_id: None,
                        source: Some(source),
                        fork_id: Some(effective_fork),
                        command_line: Some(&command.join(" ")),
                        cause: Some(attempt_outcome.cause),
                        input_tokens: delta.map(|u| u.input_tokens),
                        output_tokens: delta.map(|u| u.output_tokens),
                        cache_read_tokens: delta.map(|u| u.cache_read_tokens),
                        cache_write_tokens: delta.map(|u| u.cache_write_tokens),
                        cost_usd: delta.and_then(|u| u.cost_usd),
                        cost_status: delta
                            .and_then(|u| dgate_core::roster::CostStatus::parse(u.cost_status)),
                        ..Default::default()
                    },
                )
                .map(|r| dgate_core::engine::CommitWrapResult {
                    committed: false,
                    closed: false,
                    recorded: r.recorded,
                    outcome: attempt_outcome.outcome.to_string(),
                    reason: None,
                    p_after: r.p_after,
                })?;
                Ok(res)
            }
        })();
        match commit_res {
            Ok(res) => {
                committed = res.committed;
                recorded = res.recorded;
                closed = res.closed;
                if let Some(r) = res.reason {
                    reject_reason = Some(r.to_string());
                }
            }
            Err(e) => {
                crate::util::eprint_line(&format!("[dg wrap] record fallback: {e}"));
            }
        }
    }
    (committed, recorded, closed, reject_reason)
}

pub fn cmd_wrap(args: &ParsedArgs, json: bool) -> CmdResult {
    let route = parse_route(&require_flag(args, "route")?, "route")?;
    let tool_class = require_flag(args, "tool-class")?;
    let fork_opt = optional_flag(args, "fork");
    let role_opt = optional_flag(args, "role")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let label_opt = optional_flag(args, "label")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let parent_fork_opt = optional_flag(args, "parent-fork")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let source = parse_source(&optional_flag(args, "source").unwrap_or_else(|| "wrap".into()))?;
    let identity = resolve_identity(optional_flag(args, "project").as_deref())?;
    let command = args.rest.clone();
    if command.is_empty() {
        return Err(DgError::Usage(crate::args::UsageError(
            "missing child command after \"--\"".into(),
        )));
    }

    let require_artifact = optional_flag(args, "require-artifact");
    let require_nonempty = crate::args::bool_flag(args, "require-nonempty");
    let require_stdout = crate::args::bool_flag(args, "require-stdout-nonempty");
    let stall_ms = parse_int_flag(args, "stall-ms", default_stall_ms())?;
    let stall_action = parse_stall_action(args)?;
    let max_ms = parse_int_flag(args, "max-ms", 1_200_000)?;
    let heartbeat_ms = parse_int_flag(args, "heartbeat-ms", 60_000)?;
    let kill_grace_ms = parse_int_flag(args, "kill-grace-ms", 1_000)?;
    let expected_gen = if optional_flag(args, "expected-gen").is_some() {
        Some(parse_int_flag(args, "expected-gen", 0)?)
    } else {
        None
    };
    let expected_attempt = if optional_flag(args, "expected-attempt").is_some() {
        Some(parse_int_flag(args, "expected-attempt", 0)?)
    } else {
        None
    };
    let sanitize_env = crate::args::bool_flag(args, "sanitize-env");
    let allow_env: Vec<String> = optional_flag(args, "allow-env")
        .unwrap_or_default()
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();
    // 토큰 사용량 수집 원천 — auto는 자식 argv[0]에서 판별(pi·devin·agy), `bash -c`는 명시 필요
    let usage_source = parse_usage_source(args)?;
    let detected_cli = match usage_source {
        Some(Some(c)) => Some(c.as_str().to_string()),
        Some(None) => None,
        None => UsageCli::detect_command(&command).map(|c| c.as_str().to_string()),
    };
    let mut attribution = WrapAttribution {
        role: role_opt,
        label: label_opt,
        parent_fork_id: parent_fork_opt,
        cli: detected_cli,
        model: None,
    };
    let initial_meta = attribution.to_metadata_map();

    // ---------- fork 확보(DB 오류 → 폴백 fork) ----------
    let mut fork_id: Option<String> = None;
    let mut fork_conversation_id: Option<String> = None;
    let mut fork_exec_attempt: Option<i64> = None;
    let db_holder: Arc<Mutex<Option<rusqlite::Connection>>> = Arc::new(Mutex::new(None));
    {
        let db_result = (|| -> Result<Option<rusqlite::Connection>, DgError> {
            let db = open_writer(db_flag(args).as_deref())?;
            engine::settle_orphans(&db, now_ms()).map_err(DgError::Fatal)?;
            Ok(Some(db))
        })();
        match db_result {
            Ok(Some(db)) => {
                let assign = (|| -> Result<(String, Option<String>), DgError> {
                    if let Some(fk) = &fork_opt {
                        let fork = engine::get_fork(&db, fk).map_err(DgError::Fatal)?.ok_or_else(|| {
                            DgError::Usage(crate::args::UsageError(format!("fork not found: {fk}")))
                        })?;
                        if !engine::is_fork_live_status(&fork.status) {
                            return Err(DgError::Usage(crate::args::UsageError(format!(
                                "fork {fk} not open (status={})",
                                fork.status
                            ))));
                        }
                        let conv = fork.conversation_id.filter(|s| !s.is_empty());
                        Ok((fk.clone(), conv))
                    } else {
                        let post = engine::get_posterior(&db, &identity.project_id, route, &tool_class)
                            .map_err(DgError::Fatal)?;
                        let forced = engine::evaluate_forced(&db, &identity.project_id, route, &tool_class, None)
                            .map_err(DgError::Fatal)?;
                        let decision: &str = if forced.forced_split {
                            "split"
                        } else if post.p >= 0.7 {
                            "sharp"
                        } else {
                            "split"
                        };
                        let title: String = command.join(" ").chars().take(80).collect();
                        let fk = engine::issue_fork(
                            &db,
                            &IssueForkInput {
                                project_id: &identity.project_id,
                                project_label: &identity.project_label,
                                route,
                                tool_class: &tool_class,
                                decision,
                                p_at_gate: post.p,
                                basis_at_gate: post.basis,
                                forced_split: forced.forced_split,
                                conversation_id: None,
                                ttl_ms: Some(engine::TTL_EXPLORE_MS),
                                title: Some(&title),
                                metadata: (!initial_meta.is_empty()).then_some(&initial_meta),
                                now_ms: None,
                            },
                        )
                        .map_err(DgError::Fatal)?;
                        Ok((fk, None))
                    }
                })();
                match assign {
                    Ok((fk, conv)) => {
                        let exec_attempt = engine::get_fork_gen_attempt(&db, &fk)
                            .ok()
                            .flatten()
                            .map(|(_, att)| att);
                        *db_holder.lock().unwrap() = Some(db);
                        fork_id = Some(fk);
                        fork_conversation_id = conv;
                        fork_exec_attempt = exec_attempt;
                    }
                    Err(DgError::Usage(u)) => return Err(DgError::Usage(u)),
                    Err(DgError::Fatal(e)) => {
                        crate::util::eprint_line(&format!("[dg wrap] db fallback: {e}"));
                        fork_id = Some(fallback_fork_id_hex());
                    }
                }
            }
            Err(DgError::Usage(u)) => return Err(DgError::Usage(u)),
            Err(DgError::Fatal(e)) => {
                crate::util::eprint_line(&format!("[dg wrap] db fallback: {e}"));
                fork_id = Some(fallback_fork_id_hex());
            }
            _ => {}
        }
        // 집행 장치(하드 모드): strict에서 delegate_swarm은 dispatch 발급 fork로만 허용.
        // 검증 불가(fallback fork·DB 부재)도 거부 — fail-closed.
        if matches!(route, engine::RouteId::DelegateSwarm)
            && engine::read_dispatch_mode() == "strict"
        {
            let proven = fork_id.as_deref().is_some_and(|fk| {
                db_holder
                    .lock()
                    .ok()
                    .and_then(|g| g.as_ref().map(|db| engine::fork_has_dispatch_provenance(db, fk)))
                    .unwrap_or(false)
            });
            if !proven {
                return Err(DgError::Usage(crate::args::UsageError(
                    "strict dispatch 모드: delegate_swarm 워커는 dg dispatch가 발급한 --fork로만 실행할 수 있다 \
                     — dg dispatch --task-kind <종류> 먼저 (해제: dg dispatch-mode off)"
                        .to_string(),
                )));
            }
        }
    }

    let effective_fork = fork_id.clone().unwrap_or_else(fallback_fork_id_hex);
    let is_fallback_fork = effective_fork.starts_with("fk_fallback_");

    // fork 미지정(--fork 생략) 또는 fallback(fk_fallback_) wrap은 env 주입 없음(기존 워크플로우 회귀 0)
    let fork_ctx = fork_context_env(
        if fork_opt.is_some() {
            Some(effective_fork.as_str())
        } else {
            None
        },
        fork_conversation_id.as_deref(),
    );

    let child_env = if sanitize_env {
        let mut env_map = build_sanitized_child_env(&allow_env);
        env_map.extend(fork_ctx);
        Some(env_map)
    } else if !fork_ctx.is_empty() {
        let mut env_map: BTreeMap<String, String> = std::env::vars().collect();
        env_map.extend(fork_ctx);
        Some(env_map)
    } else {
        None
    };

    // ---------- 시도 루프: 실패 원인이 재시도 대상이면 `dg attempt` 범프 뒤 재실행 ----------
    let retry_max = parse_retry_flag(args)?;
    let retry_causes = parse_retry_causes(args)?;
    let attempt_outcome = execute_wrap_retry_loop(
        &db_holder,
        &identity,
        route,
        &tool_class,
        source,
        &effective_fork,
        &command,
        require_stdout,
        require_artifact.as_deref(),
        require_nonempty,
        retry_max,
        &retry_causes,
        fork_exec_attempt,
        |_attempt_idx, exec_attempt| {
            let started_epoch_ms = now_ms();
            let run = run_wrapped_child(
                &command,
                child_env.clone(),
                stall_ms,
                stall_action,
                max_ms,
                heartbeat_ms,
                kill_grace_ms,
                Some(Arc::clone(&db_holder)),
                Some(effective_fork.clone()),
                started_epoch_ms,
                exec_attempt,
            )
            .unwrap_or_else(|err| {
                // 스폰 실패 — run 결과와 동일 형태로 정리(원인은 stderr에 노출)
                crate::util::eprint_line(&format!("[dg wrap] spawn failed: {err}"));
                WrapRunResult {
                    exit_code: None,
                    signal: None,
                    spawn_error: Some(err.to_string()),
                    duration_ms: 0,
                    stalled: false,
                    timed_out: false,
                    stdout_non_empty: false,
                    first_non_blank_line: None,
                    tail_lines: Vec::new(),
                }
            });

            // ---------- 토큰 사용량 수집(자식 종료 뒤, 원천별 읽기 전용 조회) ----------
            let usage_rec: Option<dgate_core::usage::UsageRecord> = if run.spawn_error.is_some() {
                None
            } else {
                match usage_source {
                    Some(explicit) => explicit,
                    None => UsageCli::detect_command(&command),
                }
                .and_then(|cli| collect_usage_after_exit(cli, started_epoch_ms, now_ms()))
            };
            (run, usage_rec)
        },
    );

    if let Some(u) = attempt_outcome.usage_acc.as_ref() {
        if let Some(cli) = u.cli.filter(|s| !s.is_empty()) {
            attribution.cli = Some(cli.to_string());
        }
        if let Some(model) = u.model.as_deref().filter(|s| !s.is_empty()) {
            attribution.model = Some(model.to_string());
        }
    }
    let commit_meta = attribution.to_metadata_map();
    let (committed, recorded, closed, reject_reason) = commit_wrap_final(
        &db_holder,
        is_fallback_fork,
        &effective_fork,
        &identity,
        route,
        &tool_class,
        source,
        &command,
        expected_gen,
        expected_attempt,
        &attempt_outcome,
        (!commit_meta.is_empty()).then_some(&commit_meta),
    );

    // JSON 요약 출력은 전체 시도 합산(usage_acc) 기준
    let usage_rec = attempt_outcome.usage_acc;
    let run = attempt_outcome.run;
    let cause = attempt_outcome.cause;
    let outcome = attempt_outcome.outcome;
    let ok = attempt_outcome.ok;
    let attempt_idx = attempt_outcome.attempt_idx;
    let pricing_path: Option<String> = usage_rec
        .as_ref()
        .and_then(|u| u.pricing_file.as_ref())
        .map(|p| p.display().to_string());

    let exit_code: i64 = match run.exit_code {
        Some(c) => c,
        None => match run.signal {
            Some(sig) => 128 + signal_exit_offset(sig) as i64,
            None => 127,
        },
    };
    let mut summary = Map::new();
    summary.insert("fork_id".into(), json!(effective_fork));
    summary.insert("exit_code".into(), json!(exit_code));
    summary.insert("ok".into(), json!(if ok { 1 } else { 0 }));
    summary.insert("cause".into(), json!(cause.as_str()));
    summary.insert("outcome".into(), json!(outcome));
    summary.insert("committed".into(), json!(committed));
    summary.insert("recorded".into(), json!(recorded));
    summary.insert("closed".into(), json!(closed));
    summary.insert("stalled".into(), json!(run.stalled));
    summary.insert("timed_out".into(), json!(run.timed_out));
    summary.insert("duration_ms".into(), json!(run.duration_ms));
    summary.insert("attempts".into(), json!(attempt_idx + 1));
    if let Some(u) = &usage_rec {
        summary.insert("usage_calls_total".into(), json!(u.calls));
    }
    summary.insert("tail_lines".into(), json!(run.tail_lines));
    if let Some(r) = reject_reason {
        summary.insert("reason".into(), json!(r));
    }
    if let Some(u) = &usage_rec {
        let mut usage = Map::new();
        usage.insert("cli".into(), json!(u.cli));
        usage.insert("model".into(), json!(u.model));
        usage.insert("calls".into(), json!(u.calls));
        usage.insert("input_tokens".into(), json!(u.input_tokens));
        usage.insert("output_tokens".into(), json!(u.output_tokens));
        usage.insert("cache_read_tokens".into(), json!(u.cache_read_tokens));
        usage.insert("cache_write_tokens".into(), json!(u.cache_write_tokens));
        usage.insert("cost_usd".into(), json!(u.cost_usd));
        usage.insert("cost_status".into(), json!(u.cost_status));
        usage.insert("pricing".into(), json!(pricing_path));
        summary.insert("usage".into(), Value::Object(usage));
    }
    let summary_value = Value::Object(summary);
    {
        let mut se = std::io::stderr().lock();
        let _ = writeln!(se, "{summary_value}");
    }
    if json {
        let mut so = std::io::stdout().lock();
        let _ = writeln!(so, "{summary_value}");
    }
    Ok(exit_code as i32)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_source_parsing() {
        let mk = |s: &str| {
            let mut a = ParsedArgs::default();
            a.flags.insert("usage-source".into(), s.into());
            a
        };
        assert_eq!(parse_usage_source(&mk("auto")).unwrap(), None);
        assert_eq!(parse_usage_source(&mk("none")).unwrap(), Some(None));
        assert_eq!(parse_usage_source(&mk("devin")).unwrap(), Some(Some(UsageCli::Devin)));
        assert!(parse_usage_source(&mk("bogus")).is_err());
        let no_flag = ParsedArgs::default();
        let saved = std::env::var("DGATE_USAGE_SOURCE").ok();
        std::env::set_var("DGATE_USAGE_SOURCE", "pi");
        assert_eq!(parse_usage_source(&no_flag).unwrap(), Some(Some(UsageCli::Pi)));
        match saved {
            Some(v) => std::env::set_var("DGATE_USAGE_SOURCE", v),
            None => std::env::remove_var("DGATE_USAGE_SOURCE"),
        }
    }

    #[test]
    fn fork_context_env_handles_owned_standalone_fallback_and_none() {
        let full = fork_context_env(Some("fk_abc123"), Some("conv-sub-1"));
        assert_eq!(full.get("HERDR_FORK_ID").map(String::as_str), Some("fk_abc123"));
        assert_eq!(full.get("HERDR_CONVERSATION").map(String::as_str), Some("conv-sub-1"));
        assert_eq!(full.len(), 2);

        let fork_only = fork_context_env(Some("fk_abc123"), None);
        assert_eq!(fork_only.get("HERDR_FORK_ID").map(String::as_str), Some("fk_abc123"));
        assert!(!fork_only.contains_key("HERDR_CONVERSATION"));
        assert_eq!(fork_only.len(), 1);

        assert!(fork_context_env(Some("fk_fallback_deadbeef"), Some("conv-sub-1")).is_empty());
        assert!(fork_context_env(None, Some("conv-sub-1")).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn parse_ps_cputime_ms_formats() {
        assert_eq!(parse_ps_cputime_ms("0:01.25"), Some(1_250));
        assert_eq!(parse_ps_cputime_ms("01:02:03.50"), Some(3_723_500));
        assert_eq!(parse_ps_cputime_ms("1-00:00:01"), Some(86_401_000));
        assert_eq!(parse_ps_cputime_ms("  "), None);
    }

    #[test]
    fn resolve_command0_preserves_explicit_paths_and_unknown_bins() {
        assert_eq!(resolve_command0("/usr/local/bin/pi"), "/usr/local/bin/pi");
        assert_eq!(resolve_command0("echo"), "echo");
    }

    #[test]
    fn retry_records_delta_only_no_double_counting_and_merges_attribution_metadata() {
        let dir = std::env::temp_dir().join(format!("dg-wrap-retry-delta-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("decision.db");
        let conn = dgate_core::db::open_db(
            Some(db_path.to_str().unwrap()),
            dgate_core::db::OpenDbOptions::default(),
        )
        .unwrap();
        let mut init_meta = Map::new();
        init_meta.insert("dispatch".into(), json!(true));
        init_meta.insert("task_kind".into(), json!("single_edit"));
        let fork_id = engine::issue_fork(
            &conn,
            &IssueForkInput {
                project_id: "p_retry",
                project_label: "p_retry",
                route: engine::RouteId::FileSelect,
                tool_class: "file_edit",
                decision: "split",
                p_at_gate: 0.6,
                basis_at_gate: engine::DecisionBasis::Prior,
                forced_split: false,
                conversation_id: None,
                ttl_ms: Some(engine::TTL_EXPLORE_MS),
                title: Some("retry delta test"),
                metadata: Some(&init_meta),
                now_ms: None,
            },
        )
        .unwrap();
        let db_holder = Arc::new(Mutex::new(Some(conn)));
        let identity = dgate_core::db::ProjectIdentity {
            project_id: "p_retry".to_string(),
            project_label: "p_retry".to_string(),
        };
        let cmd = vec!["pi".to_string(), "-p".to_string(), "hi".to_string()];

        // Attempt 0: transient_network 실패 (1000 in / 200 out, $0.10)
        // Attempt 1: 성공 (400 in / 80 out, $0.04)
        let outcome = execute_wrap_retry_loop(
            &db_holder,
            &identity,
            engine::RouteId::FileSelect,
            "file_edit",
            engine::EventSource::Wrap,
            &fork_id,
            &cmd,
            false,
            None,
            false,
            1,
            &[FailureCause::TransientNetwork],
            Some(1),
            |attempt_idx, _exec_att| {
                if attempt_idx == 0 {
                    (
                        WrapRunResult {
                            exit_code: Some(1),
                            signal: None,
                            spawn_error: None,
                            duration_ms: 10,
                            stalled: false,
                            timed_out: false,
                            stdout_non_empty: false,
                            first_non_blank_line: None,
                            tail_lines: vec!["503 network error".to_string()],
                        },
                        Some(usage::UsageRecord {
                            input_tokens: 1_000,
                            output_tokens: 200,
                            cache_read_tokens: 50,
                            cache_write_tokens: 10,
                            cost_usd: Some(0.10),
                            cost_status: "reported",
                            cli: Some("pi"),
                            model: Some("glm-5.3".to_string()),
                            calls: 1,
                            pricing_file: None,
                        }),
                    )
                } else {
                    (
                        WrapRunResult {
                            exit_code: Some(0),
                            signal: None,
                            spawn_error: None,
                            duration_ms: 12,
                            stalled: false,
                            timed_out: false,
                            stdout_non_empty: true,
                            first_non_blank_line: Some("ok".to_string()),
                            tail_lines: vec!["ok".to_string()],
                        },
                        Some(usage::UsageRecord {
                            input_tokens: 400,
                            output_tokens: 80,
                            cache_read_tokens: 20,
                            cache_write_tokens: 5,
                            cost_usd: Some(0.04),
                            cost_status: "reported",
                            cli: Some("pi"),
                            model: Some("glm-5.3".to_string()),
                            calls: 1,
                            pricing_file: None,
                        }),
                    )
                }
            },
        );
        assert!(outcome.ok);
        assert_eq!(outcome.attempt_idx, 1);
        // 요약용 누적 usage_acc = attempt0 + attempt1
        let acc = outcome.usage_acc.as_ref().unwrap();
        assert_eq!(acc.input_tokens, 1_400);
        assert_eq!(acc.output_tokens, 280);
        // 최종 커밋용 순증분 = attempt1만
        let delta = outcome.final_usage_delta.as_ref().unwrap();
        assert_eq!(delta.input_tokens, 400);
        assert_eq!(delta.output_tokens, 80);

        let attr = WrapAttribution {
            role: Some("coder".to_string()),
            label: Some("coder-fk_root-a1".to_string()),
            parent_fork_id: Some("fk_root".to_string()),
            cli: acc.cli.map(str::to_string),
            model: acc.model.clone(),
        };
        let meta_map = attr.to_metadata_map();
        let (committed, recorded, closed, reject_reason) = commit_wrap_final(
            &db_holder,
            false,
            &fork_id,
            &identity,
            engine::RouteId::FileSelect,
            "file_edit",
            engine::EventSource::Wrap,
            &cmd,
            None,
            None,
            &outcome,
            Some(&meta_map),
        );
        assert!(committed && recorded && closed && reject_reason.is_none());

        let guard = db_holder.lock().unwrap();
        let db = guard.as_ref().unwrap();
        // 개별 행 검증: dg_wrap_retry = attempt0(1000), dg_wrap = attempt1(400)
        let retry_in: i64 = db
            .query_row(
                "SELECT input_tokens FROM decision_events WHERE fork_id = ?1 AND tool_name = 'dg_wrap_retry'",
                [&fork_id],
                |r| r.get(0),
            )
            .unwrap();
        let final_in: i64 = db
            .query_row(
                "SELECT input_tokens FROM decision_events WHERE fork_id = ?1 AND tool_name = 'dg_wrap'",
                [&fork_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(retry_in, 1_000);
        assert_eq!(final_in, 400);
        // 전체 SUM이 정확히 attempt0 + attempt1(1400) — 이중 집계(2400) 차단 검증!
        let (sum_in, sum_out, sum_usd): (i64, i64, f64) = db
            .query_row(
                "SELECT SUM(input_tokens), SUM(output_tokens), SUM(cost_usd) FROM decision_events WHERE fork_id = ?1",
                [&fork_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(sum_in, 1_400);
        assert_eq!(sum_out, 280);
        assert!((sum_usd - 0.14).abs() < 1e-9);

        // Phase 1 메타데이터 병합: 기존 dispatch/task_kind 보존 + role/label/parent_fork_id/cli/model 추가
        let raw_meta: String = db
            .query_row(
                "SELECT metadata_json FROM forks WHERE fork_id = ?1",
                [&fork_id],
                |r| r.get(0),
            )
            .unwrap();
        let meta_val: Value = serde_json::from_str(&raw_meta).unwrap();
        assert_eq!(meta_val["dispatch"], json!(true));
        assert_eq!(meta_val["task_kind"], json!("single_edit"));
        assert_eq!(meta_val["role"], json!("coder"));
        assert_eq!(meta_val["label"], json!("coder-fk_root-a1"));
        assert_eq!(meta_val["parent_fork_id"], json!("fk_root"));
        assert_eq!(meta_val["cli"], json!("pi"));
        assert_eq!(meta_val["model"], json!("glm-5.3"));
        drop(guard);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
