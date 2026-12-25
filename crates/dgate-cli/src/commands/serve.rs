//! `dg serve` — 실시간 OS 프로세스(`ps`/`hc`/`herdr`) + SQLite 결정 게이트 SSE 웹 서버.
//!
//! 외부 크레이트 0개(Rust std `TcpListener` 단독), `127.0.0.1:<port>` 로컬호스트 전용 읽기전용 서버:
//! - `GET /` — 임베드된 실시간 Obsidian Signal 토폴로지 HTML
//! - `GET /api/snapshot` — 현재 스냅숏 JSON
//! - `GET /api/stream` — `text/event-stream` (SSE) 주기적 스냅숏 스트리밍
//! - `GET /api/footprint` — 최신 파일시스템 발자국(전체). `/api/snapshot.footprint`은 new_files 30개로 축약한 같은 데이터.
//!   파일시스템 스캔(`du`)은 전용 스레드가 15분마다(시작 10초 후 1회) 돌리고, 워커 범위 감사는
//!   스냅숏 빌드마다 최신 로스터로 다시 계산한다(워커당 git 2회, 60초 캐시). HTTP 루프 안에서 `du`는 절대 안 돈다.
//! - `GET /api/tasks?repo=<절대경로>[&todo=<위치규칙>]` — 저장소 하나의 할 일. `todo`가 없으면
//!   `<저장소>/.herdr/todo-path` 파일(한 줄, 위치규칙)을, 그것도 없으면 기본 후보를 읽는다.
//! - `POST /api/tasks/location` (JSON `{"repo","todo"}`) — 위 파일을 쓰거나(`todo` 빈 값이면) 지운다.
//!   유일한 쓰기 경로: 그 한 줄 파일만, `Content-Type: application/json` + localhost Host 요청만 허용.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use crate::args::{bool_flag, optional_flag, ParsedArgs};
use crate::commands::cf_access::{
    is_loopback_host, is_loopback_origin, CfAccessConfig, CfAccessVerifier,
};
use crate::commands::lead_wake::{
    default_wake_state_path, hc_get_blocked_reason, is_hc_send_blocked_refusal,
    is_wake_active_status, is_wake_blocked_status, LeadCandidate, PendingWake,
    RepoWakeObservation, WakeConfig, WakeManager, WakeOutcome, DEFAULT_COOLDOWN_SECS,
    DEFAULT_IDLE_GRACE_SECS, DEFAULT_MAX_CONSECUTIVE, DEFAULT_SOLO_GRACE_SECS,
};
use crate::util::prelude::*;
use crate::commands::footprint::PipelineScopeLookup;
use dgate_core::adapter::{self, DecisionApiMode};
use dgate_core::db::{open_db_safe, resolve_project_identity, OpenDbOptions};
use dgate_core::footprint::{
    audit_workers, compact, load_latest, save_snapshot, scan, FootprintConfig, FootprintSnapshot,
    WorkerAudit, SERVE_SCAN_INTERVAL,
};
use dgate_core::engine::{get_posterior, RouteId};
use dgate_core::live_sync::{
    matches_repo_scope, LiveSyncOptions, LiveSyncSnapshotter, LiveWorkerInfo, LiveWorkerSlot,
};
use dgate_core::redact::redact_secrets;
use dgate_core::stats::{fetch_fork_outcome_counts, ForkOutcomeCounts, SHARP_FLOOR};
use dgate_core::task_progress::{read_repo_task_progress, read_task_progress_at, validate_task_location_spec};
use dgate_core::telemetry::query_recent_decision_events;

const WEB_HTML: &str = include_str!("web_dashboard.html");

const ROUTES: [(&str, RouteId, &str); 4] = [
    ("file_select", RouteId::FileSelect, "어느 파일"),
    ("tool_select", RouteId::ToolSelect, "어느 도구"),
    ("retry_or_abort", RouteId::RetryOrAbort, "재시도 또는 중단"),
    ("delegate_swarm", RouteId::DelegateSwarm, "스웜 위임"),
];

fn parse_pid_from_address(addr: &str) -> Option<u64> {
    addr.strip_prefix("pid:")
        .and_then(|s| s.parse::<u64>().ok())
}

/// 워커의 owner sublead/리드 hc 주소(비어 있지 않을 때만).
fn worker_owner_address(w: &LiveWorkerInfo) -> Option<&str> {
    w.owner_address.as_deref().filter(|o| !o.is_empty())
}

/// `/tmp`, `/private/tmp`, `/var/folders`, Windows `%TEMP%` 등 임시 클론·워크트리 전용 경로인지 판별한다.
fn is_temp_workspace_path(path: &str) -> bool {
    let norm = path.strip_prefix(r"\\?\").unwrap_or(path).replace('\\', "/");
    let lower = norm.to_ascii_lowercase();
    if norm == "/tmp"
        || norm.starts_with("/tmp/")
        || norm == "/private/tmp"
        || norm.starts_with("/private/tmp/")
        || norm == "/var/tmp"
        || norm.starts_with("/var/tmp/")
        || norm.starts_with("/var/folders/")
        || norm.starts_with("/private/var/folders/")
        || lower.contains("/appdata/local/temp/")
        || lower.ends_with("/appdata/local/temp")
    {
        return true;
    }
    for base in [
        std::env::temp_dir(),
        std::fs::canonicalize(std::env::temp_dir()).unwrap_or_else(|_| std::env::temp_dir()),
    ] {
        let b = base.to_string_lossy();
        let b_norm = b
            .strip_prefix(r"\\?\")
            .unwrap_or(&b)
            .replace('\\', "/")
            .trim_end_matches('/')
            .to_ascii_lowercase();
        if !b_norm.is_empty() && (lower == b_norm || lower.starts_with(&format!("{b_norm}/"))) {
            return true;
        }
    }
    false
}

/// 임시 디렉터리(`/tmp/...`)에 복제한 클론·워크트리에서 도는 하위 워커의 `repo_tag`를
/// 소유 리드(직계 `owner_address` 또는 `top_level_ancestor`)의 실제 저장소 태그로 귀속한다.
/// 이렇게 해야 상단 범위 탭에 `verify-fresh` 같은 유령 탭이 생기지 않는다.
fn normalize_temp_worker_repo_tags(
    workers: &mut [LiveWorkerInfo],
    snapshotter: &LiveSyncSnapshotter,
    task_repo_cache: &mut TaskRepoCache,
) {
    let mut lead_repo_by_addr: HashMap<String, String> = HashMap::new();
    for w in workers.iter() {
        if w.slot != LiveWorkerSlot::Lead {
            continue;
        }
        let tag = w.repo_tag.trim();
        if tag.is_empty() || tag == "unknown" {
            continue;
        }
        let lead_in_temp = w
            .cwd
            .as_deref()
            .filter(|c| !c.trim().is_empty())
            .map(|c| task_repo_cache.resolve_root(c))
            .is_some_and(|r| is_temp_workspace_path(&r.to_string_lossy()));
        if !lead_in_temp {
            lead_repo_by_addr.insert(w.address.clone(), tag.to_string());
        }
    }
    if lead_repo_by_addr.is_empty() {
        return;
    }

    for w in workers.iter_mut() {
        if w.slot == LiveWorkerSlot::Lead {
            continue;
        }
        let resolved_temp = w
            .cwd
            .as_deref()
            .filter(|c| !c.trim().is_empty())
            .map(|c| task_repo_cache.resolve_root(c))
            .is_some_and(|r| is_temp_workspace_path(&r.to_string_lossy()));
        let tag_missing = w.repo_tag.trim().is_empty() || w.repo_tag == "unknown";
        if !resolved_temp && !tag_missing {
            continue;
        }
        let owner_tag = worker_owner_address(w).and_then(|owner| {
            lead_repo_by_addr.get(owner).or_else(|| {
                snapshotter
                    .top_level_ancestor(owner)
                    .and_then(|top| lead_repo_by_addr.get(&top))
            })
        });
        if let Some(tag) = owner_tag {
            w.repo_tag = tag.clone();
        }
    }
}

fn worker_to_json(
    w: &LiveWorkerInfo,
    owner_badge: Option<String>,
    cluster_size: Option<usize>,
) -> Value {
    let active = !matches!(w.status.as_deref(), Some("done" | "idle" | "error"));
    json!({
        "address": w.address,
        "pid": parse_pid_from_address(&w.address),
        "owner_address": w.owner_address,
        "terminal_address": w.terminal_address,
        "owner_badge": owner_badge,
        "cluster_size": cluster_size,
        "empty_sublead": cluster_size == Some(0),
        "slot": w.slot.as_str(),
        "name": w.name,
        "cli": w.cli,
        "model": w.model,
        "effort": w.effort,
        "telemetry": w.telemetry_line(),
        "status": w.status,
        "active": active,
        "activity": w.activity,
        "cwd": w.cwd,
        "repo_tag": w.repo_tag,
        "turn": w.turn,
    })
}

fn format_hms_utc_offset(ms: i64) -> String {
    let secs = (ms / 1000).rem_euclid(86_400);
    // KST(+09:00) 기본 표시 — 간단 로컬 시계용
    let local = (secs + 9 * 3600) % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        local / 3600,
        (local % 3600) / 60,
        local % 60
    )
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn run_command_capture(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        stdout.read_to_end(&mut buf).ok()?;
        Some(String::from_utf8_lossy(&buf).to_string())
    });
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                let _ = child.wait();
                return reader.join().ok().flatten().map(|s| s.trim().to_string());
            }
            Ok(None) => {
                let elapsed = started.elapsed();
                if elapsed >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                let step = if elapsed < Duration::from_millis(50) { 5 } else { 20 };
                std::thread::sleep(Duration::from_millis(step));
            }
            Err(_) => return None,
        }
    }
}

fn parse_git_worktree_count(output: &str) -> usize {
    output
        .lines()
        .filter(|line| line.starts_with("worktree "))
        .count()
}

fn parse_recent_commits_output(output: &str) -> Vec<Value> {
    output
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(3, '\u{1f}');
            let hash = parts.next()?.trim();
            let subject = parts.next()?.trim();
            let rel_time = parts.next()?.trim();
            if hash.is_empty() {
                return None;
            }
            Some(json!({
                "hash": hash,
                "subject": subject,
                "rel_time": rel_time,
            }))
        })
        .collect()
}

/// `git worktree list --porcelain` → [{path, head, branch}] (최대 60개, detached는 "(detached)").
fn parse_git_worktree_list(out: &str) -> Vec<Value> {
    let mut list: Vec<Value> = Vec::new();
    let mut cur: Option<(String, String, String)> = None;
    for line in out.lines() {
        if let Some(p) = line.strip_prefix("worktree ") {
            if let Some((p, h, b)) = cur.take() {
                list.push(json!({"path": p, "head": h, "branch": b}));
            }
            cur = Some((p.to_string(), String::new(), String::new()));
        } else if let Some(h) = line.strip_prefix("HEAD ") {
            if let Some(c) = cur.as_mut() { c.1 = h.to_string(); }
        } else if let Some(b) = line.strip_prefix("branch refs/heads/") {
            if let Some(c) = cur.as_mut() { c.2 = b.to_string(); }
        } else if line.trim() == "detached" {
            if let Some(c) = cur.as_mut() { c.2 = "(detached)".to_string(); }
        }
    }
    if let Some((p, h, b)) = cur.take() {
        list.push(json!({"path": p, "head": h, "branch": b}));
    }
    list.truncate(60);
    list
}

fn git_output(repo_dir: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let dir = repo_dir.to_str()?;
    let mut full_args = vec!["-C", dir];
    full_args.extend_from_slice(args);
    run_command_capture("git", &full_args, timeout).filter(|out| !out.is_empty())
}

fn repo_display_name(repo_dir: &Path) -> String {
    let canonical = repo_dir
        .canonicalize()
        .unwrap_or_else(|_| repo_dir.to_path_buf());
    canonical
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("repo")
        .to_string()
}

#[derive(Debug, Clone, PartialEq)]
struct LocalPipelineSummary {
    run_id: String,
    phase: String,
    branch: String,
    attempt: u64,
    modified_ms: u128,
}

impl LocalPipelineSummary {
    fn to_json(&self) -> Value {
        json!({
            "run_id": self.run_id,
            "phase": self.phase,
            "branch": self.branch,
            "attempt": self.attempt,
        })
    }
}

fn parse_pipeline_state_document(text: &str) -> Option<(String, String, String, u64)> {
    let value = serde_json::from_str::<Value>(text).ok()?;
    let run_id = value.get("run_id").and_then(Value::as_str)?.trim();
    if run_id.is_empty() {
        return None;
    }
    let phase = value
        .get("phase")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let branch = value
        .get("branch")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let attempt = value.get("attempt").and_then(Value::as_u64).unwrap_or(0);
    Some((run_id.to_string(), phase, branch, attempt))
}

fn file_modified_ms(path: &Path) -> u128 {
    std::fs::metadata(path)
        .and_then(|meta| meta.modified())
        .ok()
        .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|duration| duration.as_millis())
        .unwrap_or(0)
}

fn read_pipeline_summary(path: &Path) -> Option<LocalPipelineSummary> {
    let text = std::fs::read_to_string(path).ok()?;
    let (run_id, phase, branch, attempt) = parse_pipeline_state_document(&text)?;
    Some(LocalPipelineSummary {
        run_id,
        phase,
        branch,
        attempt,
        modified_ms: file_modified_ms(path),
    })
}

fn collect_pipeline_summaries(pipelines_dir: &Path) -> Vec<LocalPipelineSummary> {
    let mut summaries: Vec<LocalPipelineSummary> = std::fs::read_dir(pipelines_dir)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|s| s.to_str()) == Some("json"))
        .filter_map(|path| read_pipeline_summary(&path))
        .collect();
    summaries.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| a.run_id.cmp(&b.run_id))
    });
    summaries
}

fn collect_pipelines_json(pipelines_dir: &Path) -> Value {
    let summaries = collect_pipeline_summaries(pipelines_dir);
    let terminal = |phase: &str| matches!(phase, "ready_pr" | "escalated" | "failed");
    let total = summaries.len();
    let running = summaries
        .iter()
        .filter(|item| !terminal(item.phase.as_str()))
        .count();
    let ready_pr = summaries
        .iter()
        .filter(|item| item.phase == "ready_pr")
        .count();
    let escalated = summaries
        .iter()
        .filter(|item| item.phase == "escalated")
        .count();
    let recent: Vec<Value> = summaries
        .iter()
        .take(8)
        .map(LocalPipelineSummary::to_json)
        .collect();
    json!({
        "total": total,
        "running": running,
        "ready_pr": ready_pr,
        "escalated": escalated,
        "recent": recent,
    })
}

/// 로컬 저장소의 마크다운 체크박스 할 일(TUI·GPUI Lead 카드와 같은 원천, 읽기전용).
/// 파일이 없으면 `null` — HTML은 이를 빈 상태로 그린다.
fn collect_tasks_json(repo_dir: &Path) -> Value {
    tasks_json_of(read_repo_task_progress(repo_dir).as_ref())
}

/// `TaskProgress` → 웹 JSON. 없으면 `null` — HTML은 이를 빈 상태로 그린다.
fn tasks_json_of(tp: Option<&dgate_core::task_progress::TaskProgress>) -> Value {
    match tp {
        Some(tp) => {
            // 등급·번호 순(P0-1, P0-2 … P1-1)으로 기본 정렬하되, 문서 원본 순서(idx)도 함께 전달해
            // 대시보드에서 문서순·최신순(역순) 등 다양한 정렬 전환을 지원한다.
            let mut order: Vec<usize> = (0..tp.items.len()).collect();
            order.sort_by_key(|&i| dgate_core::task_progress::task_sort_key(&tp.items[i].text, i));
            let items: Vec<Value> = order
                .into_iter()
                .map(|file_idx| {
                    let item = &tp.items[file_idx];
                    json!({"text": item.text, "done": item.done, "idx": file_idx})
                })
                .collect();
            json!({
                "source_name": tp.source_name,
                "done": tp.done,
                "total": tp.total,
                "pct": tp.pct,
                "items": items,
                // 개수는 전체를 세지만 목록은 `MAX_ITEMS`에서 잘린다 — 빠진 개수를 알려
                // 대시보드가 미완료 항목 없음으로 오판하지 않게 한다.
                "omitted": tp.total.saturating_sub(tp.items.len()),
            })
        }
        None => Value::Null,
    }
}

const TODO_PATH_FILE: &str = ".herdr/todo-path";
const MAX_TODO_LOCATION_BODY: usize = 4 * 1024;

/// `<repo>/.herdr/todo-path`의 위치 규칙(한 줄). 없거나 비어 있거나 규칙이 잘못됐으면 None(기본 탐색).
fn read_todo_location_file(repo_dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(repo_dir.join(TODO_PATH_FILE)).ok()?;
    let spec = text.lines().next()?.trim().to_string();
    match spec.is_empty() || validate_task_location_spec(&spec).is_err() {
        true => None,
        false => Some(spec),
    }
}

/// 저장소의 할 일: 지정 위치(`.herdr/todo-path`)이 있으면 거기서, 없으면 기본 후보에서. (읽기전용)
fn read_repo_tasks(repo_dir: &Path) -> Value {
    match read_todo_location_file(repo_dir) {
        Some(spec) => match read_task_progress_at(repo_dir, &spec) {
            Ok(tp) => tasks_json_of(tp.as_ref()),
            Err(_) => Value::Null,
        },
        None => collect_tasks_json(repo_dir),
    }
}

fn collect_local_repo(repo_dir: &Path) -> Value {
    let todo_location = read_todo_location_file(repo_dir);
    let branch = git_output(
        repo_dir,
        &["rev-parse", "--abbrev-ref", "HEAD"],
        Duration::from_secs(2),
    );
    let head = git_output(
        repo_dir,
        &["log", "-1", "--format=%h %s"],
        Duration::from_secs(2),
    );
    let wt_porcelain = git_output(
        repo_dir,
        &["worktree", "list", "--porcelain"],
        Duration::from_secs(2),
    );
    let worktree_count = wt_porcelain
        .as_deref()
        .map(parse_git_worktree_count)
        .unwrap_or(0);
    let worktrees = wt_porcelain
        .as_deref()
        .map(parse_git_worktree_list)
        .unwrap_or_default();
    let recent_commits = git_output(
        repo_dir,
        &["log", "-6", "--format=%h%x1f%s%x1f%cr"],
        Duration::from_secs(2),
    )
    .map(|out| parse_recent_commits_output(&out))
    .unwrap_or_default();
    let pipelines = collect_pipelines_json(&repo_dir.join(".herdr").join("pipelines"));

    json!({
        "name": repo_display_name(repo_dir),
        "branch": branch,
        "head": head,
        "worktree_count": worktree_count,
        "worktrees": worktrees,
        "recent_commits": recent_commits,
        "pipelines": pipelines,
        "tasks": read_repo_tasks(repo_dir),
        "todo_location": todo_location,
        "path": repo_dir
            .canonicalize()
            .unwrap_or_else(|_| repo_dir.to_path_buf())
            .to_string_lossy()
            .into_owned(),
        "fetched_at": format_hms_utc_offset(now_ms()),
    })
}

struct LocalRepoCache {
    last_refresh: Option<Instant>,
    data: Value,
}

impl LocalRepoCache {
    fn new() -> Self {
        Self {
            last_refresh: None,
            data: json!({}),
        }
    }

    fn snapshot(&mut self, repo_dir: &Path) -> Value {
        let stale = self
            .last_refresh
            .map(|at| at.elapsed() >= Duration::from_secs(5))
            .unwrap_or(true);
        if stale {
            self.data = collect_local_repo(repo_dir);
            self.last_refresh = Some(Instant::now());
        }
        self.data.clone()
    }
}

// ---------- 저장소별 할 일 묶음(2차) ----------
//
// 워커 `cwd` → git 저장소 루트 해석 결과와 할 일 JSON을 폴러 스레드 하나가 들고 있다.
// 루트 해석(파일 읽기)은 TTL 캐시 + cwd 종류 상한으로 비용을 막고, 해석된 저장소는
// 프로세스 기동 뒤 한 번이라도 본 것을 `seen`(선택 목록 후보)으로 누적한다.
// 연결 git 워크트리(`../<repo>-worktrees/<name>`)는 부모 저장소 루트로 환원되어 한 묶음이 된다.
const TASK_REPO_ROOT_TTL: Duration = Duration::from_secs(10);
const TASK_REPO_TASKS_TTL: Duration = Duration::from_secs(5);
const TASK_REPO_CWD_CAP: usize = 16;

#[derive(Default)]
struct TaskRepoCache {
    roots: HashMap<PathBuf, (Instant, PathBuf)>,
    tasks: HashMap<(PathBuf, Option<String>), (Instant, Value)>,
    /// 저장소 루트 → (조회 시각, branch·head·worktree 수). 60s TTL.
    git: HashMap<PathBuf, (Instant, Value)>,
    /// repo_tag → 저장소 루트(기동 후 본 것 전부).
    seen: BTreeMap<String, PathBuf>,
}

impl TaskRepoCache {
    /// 워커 cwd의 저장소 루트 — 연결 git 워크트리는 부모(메인) 저장소 루트로 환원한다.
    /// git 저장소가 아니면 정규화 경로(또는 cwd 자체)로 떨어진다. git 프로세스는 쓰지 않는다.
    fn resolve_root(&mut self, cwd: &str) -> PathBuf {
        let key = PathBuf::from(cwd);
        if let Some((at, root)) = self.roots.get(&key) {
            if at.elapsed() < TASK_REPO_ROOT_TTL {
                return root.clone();
            }
        }
        let root = dgate_core::live_sync::resolve_repo_root(&key)
            .or_else(|| key.canonicalize().ok())
            .unwrap_or_else(|| key.clone());
        if self.roots.len() >= 64 {
            self.roots.clear();
        }
        self.roots.insert(key, (Instant::now(), root.clone()));
        root
    }

    /// 위치 규칙(`.herdr/todo-path`)이 바뀌면 바로 다시 읽도록 캐시 키에 규칙을 넣는다.
    fn tasks(&mut self, root: &Path) -> Value {
        let spec = read_todo_location_file(root);
        let key = (root.to_path_buf(), spec.clone());
        if let Some((at, data)) = self.tasks.get(&key) {
            if at.elapsed() < TASK_REPO_TASKS_TTL {
                return data.clone();
            }
        }
        let data = match &spec {
            Some(s) => read_task_progress_at(root, s).map(|tp| tasks_json_of(tp.as_ref())).unwrap_or(Value::Null),
            None => collect_tasks_json(root),
        };
        if self.tasks.len() >= 64 {
            self.tasks.clear();
        }
        self.tasks.insert(key, (Instant::now(), data.clone()));
        data
    }

    /// 저장소의 branch·HEAD·worktree 수(git 프로세스 3회, 60s 캐시). git 저장소가 아니면 빈 객체.
    fn git_info(&mut self, root: &Path) -> Value {
        if let Some((at, v)) = self.git.get(root) {
            if at.elapsed() < Duration::from_secs(60) {
                return v.clone();
            }
        }
        let v = match git_output(root, &["rev-parse", "--abbrev-ref", "HEAD"], Duration::from_secs(2)) {
            Some(b) => {
                let head = git_output(root, &["log", "-1", "--format=%h%x1f%s%x1f%cr"], Duration::from_secs(2));
                let wt_out = git_output(root, &["worktree", "list", "--porcelain"], Duration::from_secs(2));
                let worktrees = wt_out.as_deref().map(parse_git_worktree_count).unwrap_or(0);
                // worktree 목록(경로·HEAD·브랜치) — 최대 60개. 대시보드에서 'wt N'을 누르면 펼쳐 보인다.
                let wt_list = wt_out.as_deref().map(parse_git_worktree_list).unwrap_or_default();
                let (hx, s, t) = head
                    .map(|x| {
                        let mut it = x.split('\x1f');
                        (it.next().unwrap_or("").trim().to_string(), it.next().unwrap_or("").trim().to_string(), it.next().unwrap_or("").trim().to_string())
                    })
                    .unwrap_or_default();
                json!({"branch": b.trim(), "head": hx, "head_subject": s, "head_time": t, "worktree_count": worktrees, "worktrees": wt_list})
            }
            None => json!({}),
        };
        if self.git.len() >= 64 {
            self.git.clear();
        }
        self.git.insert(root.to_path_buf(), (Instant::now(), v.clone()));
        v
    }

    /// 워커 목록으로 저장소별 할 일 묶음과 seen 목록을 만든다. 반환은 모두 repo_tag 오름차순.
    /// `task_repos`에서 기준 저장소(`local_repo.tasks`가 이미 그린다)는 뺀다.
    fn collect<'a>(
        &mut self,
        workers: impl IntoIterator<Item = (Option<&'a str>, &'a str)>,
        base_root: &Path,
        base_tag: &str,
    ) -> (Vec<Value>, Vec<Value>) {
        let mut cwds: BTreeMap<String, &str> = BTreeMap::new();
        for (cwd, tag) in workers {
            let tag = tag.trim();
            if tag.is_empty() || tag == "unknown" {
                continue;
            }
            if let Some(cwd) = cwd.filter(|c| !c.trim().is_empty()) {
                cwds.entry(cwd.to_string()).or_insert(tag);
            }
        }
        // 같은 tag에 루트가 여럿(연결 워크트리)이면 경로가 가장 짧은 쪽을 대표로 삼는다.
        let mut roots_by_tag: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();
        for (cwd, tag) in cwds.into_iter().take(TASK_REPO_CWD_CAP) {
            roots_by_tag
                .entry(tag.to_string())
                .or_default()
                .insert(self.resolve_root(&cwd));
        }
        roots_by_tag
            .entry(base_tag.to_string())
            .or_default()
            .insert(base_root.to_path_buf());

        let mut repos: Vec<Value> = Vec::new();
        let mut seen: Vec<Value> = Vec::new();
        for (tag, roots) in &roots_by_tag {
            let root = roots
                .iter()
                .min_by_key(|p| (p.components().count(), p.as_os_str().to_string_lossy().into_owned()))
                .expect("non-empty");
            self.seen.insert(tag.clone(), root.clone());
            if root == base_root {
                continue;
            }
            repos.push(json!({
                "repo": tag,
                "path": root.to_string_lossy(),
                "tasks": self.tasks(root),
                "todo_location": read_todo_location_file(root),
                "git": self.git_info(root),
            }));
        }
        for (tag, root) in &self.seen {
            seen.push(json!({"repo": tag, "path": root.to_string_lossy()}));
        }
        (repos, seen)
    }
}

/// `GET /api/tasks?repo=` 입력 검증 — 존재하는 절대 경로 디렉터리만 허용한다(git 저장소가 아니어도 된다:
/// 할 일 폴더가 git 밖에 있을 수 있다). 응답은 체크박스 항목·개수만 돌려주고 본문은 돌려주지 않는다.
fn validate_tasks_repo(raw: &str) -> Result<PathBuf, &'static str> {
    let p = PathBuf::from(raw);
    if !p.is_absolute() {
        return Err("repo must be an absolute path");
    }
    let p = p.canonicalize().map_err(|_| "repo path not found")?;
    if !p.is_dir() {
        return Err("repo is not a directory");
    }
    Ok(p)
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct DiskUsage {
    used_kb: u64,
    total_kb: u64,
    free_kb: u64,
    pct: f64,
}

fn parse_df_k_output(output: &str) -> Option<DiskUsage> {
    let mut fallback = None;
    for line in output.lines().skip(1) {
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() < 5 {
            continue;
        }
        let (Ok(total_kb), Ok(used_kb), Ok(free_kb)) = (
            cols[1].parse::<u64>(),
            cols[2].parse::<u64>(),
            cols[3].parse::<u64>(),
        ) else {
            continue;
        };
        let pct = cols[4]
            .trim_end_matches('%')
            .parse::<f64>()
            .unwrap_or_else(|_| {
                if total_kb == 0 {
                    0.0
                } else {
                    used_kb as f64 * 100.0 / total_kb as f64
                }
            });
        let usage = DiskUsage {
            used_kb,
            total_kb,
            free_kb,
            pct,
        };
        if cols.last() == Some(&"/") {
            return Some(usage);
        }
        if fallback.is_none() {
            fallback = Some(usage);
        }
    }
    fallback
}

fn kb_to_gb(kb: u64) -> f64 {
    kb as f64 / 1024.0 / 1024.0
}

fn collect_disk_usage() -> Value {
    let usage = run_command_capture("df", &["-k", "/"], Duration::from_secs(2))
        .as_deref()
        .and_then(parse_df_k_output);
    match usage {
        Some(d) => json!({
            "ok": true,
            "used_gb": round1(kb_to_gb(d.used_kb)),
            "total_gb": round1(kb_to_gb(d.total_kb)),
            "free_gb": round1(kb_to_gb(d.free_kb)),
            "pct": round1(d.pct),
        }),
        None => json!({ "ok": false, "used_gb": 0, "total_gb": 0, "free_gb": 0, "pct": 0 }),
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct RamUsage {
    used_bytes: u64,
    total_bytes: u64,
}

fn bytes_to_gb(bytes: u64) -> f64 {
    bytes as f64 / 1024.0 / 1024.0 / 1024.0
}

fn bytes_to_mb(bytes: u64) -> u64 {
    bytes / 1024 / 1024
}

fn parse_macos_vm_stat(output: &str, total_bytes: u64) -> Option<RamUsage> {
    let mut page_size = 4096u64;
    let mut active = 0u64;
    let mut wired = 0u64;
    let mut compressed = 0u64;
    for line in output.lines() {
        if line.contains("page size of") {
            page_size = line
                .split_whitespace()
                .filter_map(|tok| tok.parse::<u64>().ok())
                .next()
                .unwrap_or(4096);
            continue;
        }
        let Some((name, raw_pages)) = line.split_once(':') else {
            continue;
        };
        let pages = raw_pages
            .trim()
            .trim_end_matches('.')
            .parse::<u64>()
            .unwrap_or(0);
        match name.trim() {
            "Pages active" => active = pages,
            "Pages wired down" => wired = pages,
            "Pages occupied by compressor" => compressed = pages,
            _ => {}
        }
    }
    if total_bytes == 0 {
        return None;
    }
    Some(RamUsage {
        used_bytes: active.saturating_add(wired).saturating_add(compressed) * page_size,
        total_bytes,
    })
}

fn parse_linux_meminfo(output: &str) -> Option<RamUsage> {
    let mut total_kb = None;
    let mut available_kb = None;
    for line in output.lines() {
        let mut parts = line.split_whitespace();
        match (parts.next(), parts.next()) {
            (Some("MemTotal:"), Some(v)) => total_kb = v.parse::<u64>().ok(),
            (Some("MemAvailable:"), Some(v)) => available_kb = v.parse::<u64>().ok(),
            _ => {}
        }
    }
    let total = total_kb? * 1024;
    let available = available_kb? * 1024;
    Some(RamUsage {
        used_bytes: total.saturating_sub(available),
        total_bytes: total,
    })
}

fn collect_ram_usage() -> Value {
    let usage = if cfg!(target_os = "macos") {
        let total = run_command_capture("sysctl", &["-n", "hw.memsize"], Duration::from_secs(2))
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(0);
        run_command_capture("vm_stat", &[], Duration::from_secs(2))
            .as_deref()
            .and_then(|out| parse_macos_vm_stat(out, total))
    } else {
        std::fs::read_to_string("/proc/meminfo")
            .ok()
            .as_deref()
            .and_then(parse_linux_meminfo)
    };

    match usage {
        Some(ram) if ram.total_bytes > 0 => json!({
            "ok": true,
            "used_mb": bytes_to_mb(ram.used_bytes),
            "total_gb": round1(bytes_to_gb(ram.total_bytes)),
            "pct": round1(ram.used_bytes as f64 * 100.0 / ram.total_bytes as f64),
        }),
        _ => json!({ "ok": false, "used_mb": 0, "total_gb": 0, "pct": 0 }),
    }
}

fn collect_system_telemetry() -> Value {
    json!({
        "fetched_at": format_hms_utc_offset(now_ms()),
        "disk": collect_disk_usage(),
        "ram": collect_ram_usage(),
    })
}

struct SystemTelemetryCache {
    last_refresh: Option<Instant>,
    data: Value,
}

impl SystemTelemetryCache {
    fn new() -> Self {
        Self {
            last_refresh: None,
            data: json!({ "disk": {}, "ram": {} }),
        }
    }

    fn snapshot(&mut self) -> Value {
        let stale = self
            .last_refresh
            .map(|at| at.elapsed() >= Duration::from_secs(5))
            .unwrap_or(true);
        if stale {
            self.data = collect_system_telemetry();
            self.last_refresh = Some(Instant::now());
        }
        self.data.clone()
    }
}

/// 발자국 상태 — `scanned`은 스캔 스레드가(파일시스템만), `audited`는 스냅숏 빌드가(워커 감사 포함) 쓴다.
/// 워커별 감사 결과는 60초 캐시(워커 주소 기준) — 1.5초 폴링마다 git을 돌리지 않는다.
/// 발자국 즉시 재스캔 요청 플래그 — `POST /api/footprint/scan`이 세우고 스캔 스레드가 소비한다.
type ScanKick = Arc<(Mutex<bool>, std::sync::Condvar)>;

#[derive(Default)]
struct FootprintState {
    scanned: Arc<Mutex<Option<FootprintSnapshot>>>,
    audited: Arc<Mutex<Option<FootprintSnapshot>>>,
    audit_cache: HashMap<String, (Instant, WorkerAudit)>,
}

impl FootprintState {
    /// 스캔 스레드 전용 — 10초 뒤 1회, 이후 15분마다. 결과는 `scanned`와 `latest.json`에 쓴다.
    /// `kick` 플래그가 서 있으면 대기를 건너뛰고 바로 다시 스캔한다(웹의 재스캔 버튼).
    fn run_scan_loop(scanned: Arc<Mutex<Option<FootprintSnapshot>>>, kick: ScanKick) {
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(10));
            loop {
                let prev = scanned.lock().ok().and_then(|g| g.clone()).or_else(load_latest);
                let cfg = FootprintConfig {
                    prev_marker: prev.as_ref().map(|p| std::time::UNIX_EPOCH + Duration::from_secs(p.at)),
                    ..FootprintConfig::default()
                };
                let snap = scan(&cfg, prev.as_ref());
                if let Ok(mut g) = scanned.lock() {
                    *g = Some(snap.clone());
                }
                let _ = save_snapshot(&dgate_core::footprint::footprint_dir(), &snap);
                // 주기 대기 — 재스캔 요청이 들어오면 즉시 깬다(주기 자체는 15분을 유지)
                let (lock, cv) = (&kick.0, &kick.1);
                if let Ok(g) = lock.lock() {
                    if !*g {
                        let (mut g, _) = cv.wait_timeout(g, SERVE_SCAN_INTERVAL).unwrap_or_else(|e| e.into_inner());
                        let _ = &mut g;
                    }
                }
                if let Ok(mut g) = lock.lock() {
                    *g = false;
                }
            }
        });
    }

    /// `/api/snapshot.footprint`(new_files 30개 축약 + 워커 감사). 전체 JSON은 `/api/footprint`.
    fn snapshot(&mut self, workers: &[LiveWorkerInfo]) -> Value {
        let Some(fs) = self.scanned.lock().ok().and_then(|g| g.clone()) else {
            return Value::Null;
        };
        let mut audits = Vec::new();
        let lookup = PipelineScopeLookup::default();
        for w in workers {
            if w.slot == LiveWorkerSlot::Lead || w.cwd.is_none() {
                continue;
            }
            let fresh = self.audit_cache.get(&w.address).filter(|(at, _)| at.elapsed() < Duration::from_secs(60));
            let audit = match fresh {
                Some((_, a)) => Some(a.clone()),
                None => {
                    let a = audit_workers(&fs, std::slice::from_ref(w), |w| lookup.lookup(w)).into_iter().next();
                    if let Some(a) = &a {
                        self.audit_cache.insert(w.address.clone(), (Instant::now(), a.clone()));
                    }
                    a
                }
            };
            if let Some(a) = audit {
                audits.push(a);
            }
        }
        self.audit_cache.retain(|addr, _| workers.iter().any(|w| &w.address == addr));
        let mut full = fs.clone();
        full.workers = audits;
        if let Ok(mut g) = self.audited.lock() {
            *g = Some(full.clone());
        }
        serde_json::to_value(compact(&full, 30)).unwrap_or(Value::Null)
    }
}

struct PollActivity {
    sse_clients: AtomicUsize,
    last_http_ms: AtomicI64,
    wake_mu: Mutex<bool>,
    wake_cv: Condvar,
}

impl PollActivity {
    fn new() -> Self {
        Self {
            sse_clients: AtomicUsize::new(0),
            last_http_ms: AtomicI64::new(now_ms()),
            wake_mu: Mutex::new(false),
            wake_cv: Condvar::new(),
        }
    }

    fn touch_http(&self) {
        self.last_http_ms.store(now_ms(), Ordering::Relaxed);
        if let Ok(mut w) = self.wake_mu.lock() {
            *w = true;
            self.wake_cv.notify_all();
        }
    }

    fn is_idle(&self) -> bool {
        self.sse_clients.load(Ordering::Relaxed) == 0
            && now_ms().saturating_sub(self.last_http_ms.load(Ordering::Relaxed)) >= 30_000
    }

    fn wait_next(&self, active_poll_ms: u64) {
        let wait_ms = if self.is_idle() {
            (active_poll_ms * 10).max(15_000)
        } else {
            active_poll_ms
        };
        if let Ok(mut w) = self.wake_mu.lock() {
            *w = false;
            let _ = self.wake_cv.wait_timeout(w, Duration::from_millis(wait_ms));
        } else {
            std::thread::sleep(Duration::from_millis(wait_ms));
        }
    }
}

struct SseClientGuard(Arc<PollActivity>);
impl Drop for SseClientGuard {
    fn drop(&mut self) {
        self.0.sse_clients.fetch_sub(1, Ordering::Relaxed);
    }
}

fn build_web_snapshot(
    db_path: Option<&str>,
    ro_db: &mut Option<rusqlite::Connection>,
    repo_filter: Option<&PathBuf>,
    snapshotter: &mut LiveSyncSnapshotter,
    repo_dir: &Path,
    local_repo_cache: &mut LocalRepoCache,
    task_repo_cache: &mut TaskRepoCache,
    system_cache: &mut SystemTelemetryCache,
    footprint: &mut FootprintState,
    wake_mgr: &WakeManager,
    scope_tab_max: usize,
) -> (Value, Vec<PendingWake>) {
    let mut merged = snapshotter.tick_now();
    let host_process_count = merged.workers.len();
    if let Some(dir) = repo_filter {
        let dir_s = dir.to_string_lossy().into_owned();
        merged
            .workers
            .retain(|w| matches_repo_scope(w.cwd.as_deref(), Some(dir_s.as_str())));
    }
    normalize_temp_worker_repo_tags(&mut merged.workers, snapshotter, task_repo_cache);

    let mut repos: BTreeSet<String> = BTreeSet::new();
    let mut providers: BTreeMap<String, usize> = BTreeMap::new();
    for w in &merged.workers {
        if !w.repo_tag.trim().is_empty() && w.repo_tag != "unknown" {
            repos.insert(w.repo_tag.clone());
        }
        let cli = w.cli.trim();
        if !cli.is_empty() {
            *providers.entry(cli.to_string()).or_insert(0) += 1;
        }
    }

    let mut leads: Vec<&LiveWorkerInfo> = Vec::new();
    let mut verifiers: Vec<Value> = Vec::new();
    let mut advisors: Vec<Value> = Vec::new();
    let mut sub_workers: Vec<&LiveWorkerInfo> = Vec::new();

    for w in &merged.workers {
        match w.slot {
            LiveWorkerSlot::Lead => leads.push(w),
            LiveWorkerSlot::Verifier => verifiers.push(worker_to_json(w, None, None)),
            LiveWorkerSlot::Advisor => advisors.push(worker_to_json(w, None, None)),
            _ => sub_workers.push(w),
        }
    }
    // 리드 후보가 여럿(다른 저장소의 최상위 세션 포함)이면 '지금 워커를 거느리고 있는 리드'
    // 를 먼저 고른다 — 워커의 owner_address와 리드 address가 같은 것, 그중 활성 워커가
    // 달린 것 우선. 없으면 첫 후보. 후보 전체는 leads에 실어 웹이 범위 탭에 맞춰 다시 고른다.
    let is_active_worker = |w: &LiveWorkerInfo| {
        w.slot != LiveWorkerSlot::Lead
            && !matches!(w.status.as_deref(), Some("done" | "idle" | "error"))
    };
    let owners_active: HashSet<&str> = merged
        .workers
        .iter()
        .filter(|w| is_active_worker(w))
        .filter_map(|w| worker_owner_address(w))
        .collect();
    let owners_any: HashSet<&str> = merged
        .workers
        .iter()
        .filter(|w| w.slot != LiveWorkerSlot::Lead)
        .filter_map(|w| worker_owner_address(w))
        .collect();
    let lead_idx = leads
        .iter()
        .position(|l| owners_active.contains(l.address.as_str()))
        .or_else(|| leads.iter().position(|l| owners_any.contains(l.address.as_str())))
        .unwrap_or(0);
    let lead = leads.get(lead_idx).map(|w| worker_to_json(w, None, None));
    let leads_json: Vec<Value> = leads.iter().map(|w| worker_to_json(w, None, None)).collect();

    // Sublead 클러스터 그룹핑 + 활성 클러스터 우선 정렬 (TUI 동일 규칙)
    let mut sublead_idx: HashMap<String, usize> = HashMap::new();
    let mut clusters: Vec<(&LiveWorkerInfo, Vec<&LiveWorkerInfo>)> = Vec::new();
    for &w in &sub_workers {
        if w.slot == LiveWorkerSlot::Sublead {
            let idx = clusters.len();
            if !w.address.is_empty() {
                sublead_idx.entry(w.address.clone()).or_insert(idx);
            }
            if w.address.starts_with("pid:") {
                // 자식 워커의 owner는 sublead의 **터미널** 주소(전용 호스트)를 가리키므로 그 주소로도 찾는다.
                // 소속(owner_address=t155)으로는 색인하지 않는다 — 리드 직속 워커까지 이 클러스터로 묶인다.
                if let Some(term) = w.terminal_address.as_deref().filter(|s| !s.is_empty()) {
                    sublead_idx.entry(term.to_string()).or_insert(idx);
                }
            }
            clusters.push((w, Vec::new()));
        }
    }
    let mut unowned: Vec<&LiveWorkerInfo> = Vec::new();
    for &w in &sub_workers {
        if w.slot == LiveWorkerSlot::Sublead {
            continue;
        }
        if let Some(owner) = w.owner_address.as_deref().filter(|s| !s.is_empty()) {
            if let Some(&idx) = sublead_idx.get(owner) {
                clusters[idx].1.push(w);
                continue;
            }
        }
        unowned.push(w);
    }

    let mut ordered_workers: Vec<Value> = Vec::new();
    for (sub, children) in clusters.iter().filter(|(_, c)| !c.is_empty()) {
        let badge = format!("↳ {}", sub.name);
        ordered_workers.push(worker_to_json(sub, None, Some(children.len())));
        for child in children {
            ordered_workers.push(worker_to_json(child, Some(badge.clone()), None));
        }
    }
    for w in unowned {
        ordered_workers.push(worker_to_json(w, None, None));
    }
    for (sub, _) in clusters.iter().filter(|(_, c)| c.is_empty()) {
        ordered_workers.push(worker_to_json(sub, None, Some(0)));
    }
    // 워커의 소속 리드(cluster_lead) — owner가 리드면 그 리드, 아니면 hc parent 체인을 끝까지 올린
    // 최상위 조상이 리드인 경우. 서브리드(t5xm)가 띄운 워커도 리드(t155) 소속으로 묶어 범위 탭과
    // 무관하게 같은 하위 에이전트 수가 되게 한다. 소속 불명(OS 고아 프로세스)은 null.
    let lead_addrs: HashSet<&str> = leads.iter().map(|l| l.address.as_str()).collect();
    for w in ordered_workers.iter_mut() {
        let cluster_lead = w
            .get("owner_address")
            .and_then(Value::as_str)
            .filter(|o| !o.is_empty())
            .and_then(|owner| {
                if lead_addrs.contains(owner) {
                    return Some(owner.to_string());
                }
                snapshotter
                    .top_level_ancestor(owner)
                    .filter(|top| lead_addrs.contains(top.as_str()))
            });
        w["cluster_lead"] = json!(cluster_lead);
    }

    let lead_active = lead
        .as_ref()
        .and_then(|v| v.get("active"))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let verifier_active = verifiers
        .iter()
        .any(|v| v.get("active").and_then(Value::as_bool).unwrap_or(false));
    let active_worker_count = ordered_workers
        .iter()
        .filter(|w| w.get("active").and_then(Value::as_bool).unwrap_or(false))
        .count();
    let mapped_count = merged
        .workers
        .iter()
        .filter(|w| !matches!(w.status.as_deref(), Some("done" | "idle" | "error")))
        .count();
    let effort_level = lead
        .as_ref()
        .and_then(|v| v.get("effort"))
        .and_then(Value::as_str)
        .or_else(|| {
            ordered_workers.iter().find_map(|w| {
                if w.get("active").and_then(Value::as_bool).unwrap_or(false) {
                    w.get("effort").and_then(Value::as_str)
                } else {
                    None
                }
            })
        })
        .unwrap_or("unknown")
        .to_string();

    // DB 통계 (읽기전용, fail-open)
    let project_id = repo_filter.map(|d| resolve_project_identity(d).project_id);
    let mut db_live = false;
    let mut total_forks = 0i64;
    let mut open_forks = 0i64;
    let mut outcomes = ForkOutcomeCounts::default();
    let mut routes: Vec<Value> = Vec::new();
    let mut recent_events: Vec<String> = Vec::new();

    if ro_db.is_none() {
        *ro_db = open_db_safe(
            db_path,
            OpenDbOptions {
                read_only: true,
                busy_timeout_ms: Some(1500),
            },
        );
    }
    let mut drop_db = false;
    if let Some(conn) = ro_db.as_ref() {
        match conn.query_row("SELECT COUNT(*) FROM forks", [], |r| r.get::<_, i64>(0)) {
            Ok(tf) => {
                db_live = true;
                total_forks = tf;
                outcomes = fetch_fork_outcome_counts(conn, project_id.as_deref());
                open_forks = conn
                    .query_row(
                        "SELECT COUNT(*) FROM forks WHERE status IN ('open', 'waiting_human')",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap_or(0);
                let pid_key = project_id.as_deref().unwrap_or("");
                for (id, route_enum, label) in ROUTES {
                    let post = get_posterior(conn, pid_key, route_enum, "").ok();
                    let (p, samples, basis) = match post {
                        Some(pr) => (pr.p, pr.samples, pr.basis.as_str().to_string()),
                        None => (0.80, 0, "prior".to_string()),
                    };
                    let decision = if p < SHARP_FLOOR { "split" } else { "sharp" };
                    routes.push(json!({
                        "id": id,
                        "name": label,
                        "p": p,
                        "samples": samples,
                        "basis": basis,
                        "forced_split": false,
                        "decision": decision,
                    }));
                }
                recent_events = query_recent_decision_events(conn, project_id.as_deref(), 16)
                    .into_iter()
                    .map(|ev| {
                        redact_secrets(&format!(
                            "{} · [{}] {} · {} — {}",
                            format_hms_utc_offset(ev.created_at_ms),
                            ev.source,
                            ev.route,
                            ev.tool_name,
                            if ev.ok { "ok" } else { "fail" }
                        ))
                    })
                    .collect();
            }
            Err(_) => {
                drop_db = true;
            }
        }
    }
    if drop_db {
        *ro_db = None;
    }
    if !db_live {
        for (id, _, label) in ROUTES {
            routes.push(json!({
                "id": id,
                "name": label,
                "p": 0.80,
                "samples": 0,
                "basis": "prior",
                "forced_split": false,
                "decision": "sharp",
            }));
        }
    }

    let scope = match repo_filter {
        Some(p) => p
            .file_name()
            .and_then(|s| s.to_str())
            .map(|n| format!("repo:{n}"))
            .unwrap_or_else(|| "repo".to_string()),
        None => "all".to_string(),
    };

    let failure_pressure = outcomes.rework + outcomes.fail > 0;
    let local_repo_data = local_repo_cache.snapshot(repo_dir);
    let system_data = system_cache.snapshot();
    let footprint_data = footprint.snapshot(&merged.workers);
    let base_root = repo_dir.canonicalize().unwrap_or_else(|_| repo_dir.to_path_buf());
    let base_in_temp = is_temp_workspace_path(&base_root.to_string_lossy());
    // 임시 디렉터리(`/tmp/...`)에 복제한 클론 워크트리가 실제 저장소보다 짧은 경로로 뽑히거나
    // 유령 task_repos/lead_wake 항목을 만들지 않도록 비임시 환경에서는 임시 루트 워커 cwd를 제외한다.
    let task_worker_inputs: Vec<(Option<String>, String)> = merged
        .workers
        .iter()
        .filter_map(|w| {
            if !base_in_temp && w.slot != LiveWorkerSlot::Lead {
                if let Some(cwd) = w.cwd.as_deref().filter(|c| !c.trim().is_empty()) {
                    let root = task_repo_cache.resolve_root(cwd);
                    if is_temp_workspace_path(&root.to_string_lossy()) {
                        return None;
                    }
                }
            }
            Some((w.cwd.clone(), w.repo_tag.clone()))
        })
        .collect();
    let (task_repos, task_repos_seen) = task_repo_cache.collect(
        task_worker_inputs
            .iter()
            .map(|(cwd, tag)| (cwd.as_deref(), tag.as_str())),
        &base_root,
        &local_repo_data["name"].as_str().unwrap_or("repo"),
    );
    let wake_observations = collect_wake_observations(
        &base_root,
        &local_repo_data,
        &task_repos,
        &merged.workers,
        &leads,
        snapshotter,
        task_repo_cache,
    );
    let (lead_wake_json, due_wakes) = wake_mgr.evaluate(&wake_observations, now_ms());
    let active_gates = vec![
        json!({
            "id": "g1-hook-guard",
            "gate": "G1",
            "label": "dg hook --guard",
            "active": lead_active,
            "detail": "코더 투입 전 브리프·범위·완료 기준 점검",
        }),
        json!({
            "id": "g2-wrap-watchdog",
            "gate": "G2",
            "label": "dg wrap watchdog",
            "active": active_worker_count > 0,
            "detail": "하위 워커 스톨·무응답 감시",
        }),
        json!({
            "id": "g1-checkpoint",
            "gate": "G1",
            "label": "dg checkpoint",
            "active": lead_active,
            "detail": "결정 분기 전 작업 상태 체크포인트",
        }),
        json!({
            "id": "g2-backprop",
            "gate": "G2",
            "label": "dg backprop",
            "active": failure_pressure,
            "detail": "연속 오류 신호를 상위 계획으로 역전파",
        }),
        json!({
            "id": "g3-herdr-agent",
            "gate": "G3",
            "label": "herdr agent",
            "active": verifier_active || outcomes.waiting_human > 0,
            "detail": "완료 관문 독립 판정·READY_PR 승격",
        }),
    ];

    let decision_api_env = adapter::process_env_map();
    let decision_api_persisted =
        adapter::load_decision_api_persisted_at(&adapter::decision_api_config_path(&decision_api_env));
    let decision_api_status =
        adapter::resolve_decision_api_status(&decision_api_env, &decision_api_persisted);

    let snap = json!({
        "timestamp": format_hms_utc_offset(now_ms()),
        "scope": scope,
        "db_live": db_live,
        "total_forks": total_forks,
        "open_forks": open_forks,
        "decision_api": decision_api_status,
        "outcomes": {
            "pass": outcomes.pass,
            "rework": outcomes.rework,
            "fail": outcomes.fail,
            "waiting_human": outcomes.waiting_human,
        },
        "routes": routes,
        "providers": providers,
        "repos": repos.into_iter().collect::<Vec<_>>(),
        "effort_level": effort_level,
        "active_gates": active_gates,
        "lead": lead,
        "leads": leads_json,
        "scope_tab_max": scope_tab_max,
        "verifiers": verifiers,
        "advisors": advisors,
        "workers": ordered_workers,
        "recent_events": recent_events,
        "local_repo": local_repo_data,
        "task_repos": task_repos,
        "task_repos_seen": task_repos_seen,
        "lead_wake": lead_wake_json,
        "system": system_data,
        "footprint": footprint_data,
        "host_process_count": host_process_count,
        "mapped_count": mapped_count,
    });
    (snap, due_wakes)
}

fn is_hc_lead_addr(addr: &str) -> bool {
    !addr.is_empty()
        && addr.len() <= 32
        && addr
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '_')
}

fn parse_tasks_counts(tasks: &Value) -> (usize, usize, Option<String>, Vec<String>) {
    let total = tasks.get("total").and_then(Value::as_u64).unwrap_or(0) as usize;
    let done = tasks.get("done").and_then(Value::as_u64).unwrap_or(0) as usize;
    let source_name = tasks
        .get("source_name")
        .and_then(Value::as_str)
        .map(str::to_string);
    let open_samples = tasks
        .get("items")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter(|it| it.get("done").and_then(Value::as_bool) != Some(true))
                .filter_map(|it| it.get("text").and_then(Value::as_str))
                .take(5)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    (done, total, source_name, open_samples)
}

/// 저장소별 TODO 잔여·활성 에이전트·살아 있는 유휴 `hc` 리드를 집계한다.
fn collect_wake_observations(
    base_root: &Path,
    local_repo_data: &Value,
    task_repos: &[Value],
    all_workers: &[LiveWorkerInfo],
    leads: &[&LiveWorkerInfo],
    snapshotter: &LiveSyncSnapshotter,
    task_repo_cache: &mut TaskRepoCache,
) -> Vec<RepoWakeObservation> {
    let mut repo_entries: Vec<(String, String, &Value)> = Vec::new();
    let base_key = base_root.to_string_lossy().into_owned();
    let base_name = local_repo_data
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("repo")
        .to_string();
    repo_entries.push((base_key, base_name, &local_repo_data["tasks"]));
    for r in task_repos {
        if let (Some(path), Some(name)) = (
            r.get("path").and_then(Value::as_str),
            r.get("repo").and_then(Value::as_str),
        ) {
            repo_entries.push((path.to_string(), name.to_string(), &r["tasks"]));
        }
    }

    // 각 워커/리드의 cwd를 워크트리 루트 기준 정규 경로로 미리 해석한다.
    let worker_roots: Vec<Option<String>> = all_workers
        .iter()
        .map(|w| {
            w.cwd
                .as_deref()
                .filter(|c| !c.trim().is_empty())
                .map(|c| task_repo_cache.resolve_root(c).to_string_lossy().into_owned())
        })
        .collect();
    let lead_roots: Vec<Option<String>> = leads
        .iter()
        .map(|l| {
            l.cwd
                .as_deref()
                .filter(|c| !c.trim().is_empty())
                .map(|c| task_repo_cache.resolve_root(c).to_string_lossy().into_owned())
        })
        .collect();

    let mut out = Vec::with_capacity(repo_entries.len());
    for (repo_key, repo_name, tasks_val) in repo_entries {
        let (done, total, source_name, open_samples) = parse_tasks_counts(tasks_val);

        // 이 저장소에 속한 살아 있는 hc 리드 후보(경로 일치 우선, 그다음 repo_tag 일치).
        // 이 저장소에 속한 살아 있는 hc 리드 후보(경로 일치 우선, error 상태 제외).
        let mut matched_leads: Vec<(&LiveWorkerInfo, bool)> = Vec::new();
        for (idx, &l) in leads.iter().enumerate() {
            if !is_hc_lead_addr(&l.address) || matches!(l.status.as_deref(), Some("error")) {
                continue;
            }
            let root_match = lead_roots[idx].as_deref() == Some(repo_key.as_str());
            let tag_match = !repo_name.is_empty() && l.repo_tag == repo_name;
            if root_match || tag_match {
                matched_leads.push((l, root_match));
            }
        }
        // 경로 일치 우선, 같은 경로면 블록되지 않은 리드 → 현재 단독 작업 중인 리드(active)를 우선 타깃으로 삼는다.
        matched_leads.sort_by_key(|(l, exact)| {
            let blocked = is_wake_blocked_status(l.status.as_deref());
            let active = !blocked && is_wake_active_status(l.status.as_deref());
            (
                if *exact { 0 } else { 1 },
                if blocked { 1 } else { 0 },
                if active { 0 } else { 1 },
            )
        });

        let lead_addrs: HashSet<&str> = matched_leads
            .iter()
            .map(|(l, _)| l.address.as_str())
            .collect();

        let live_lead = matched_leads.first().map(|(l, _)| {
            let blocked = is_wake_blocked_status(l.status.as_deref());
            LeadCandidate {
                address: l.address.clone(),
                cli: l.cli.clone(),
                active: !blocked && is_wake_active_status(l.status.as_deref()),
                blocked,
            }
        });

        // 하위 에이전트(리드 본인 제외)만 실행 중으로 센다 — 리드 혼자 작업 중(sub=0)인 상태를 감지하기 위함.
        // OS/CLI 워커 목록과 `hc ls`의 live 자식 터미널(bash 래퍼 자문/검증기·코더 포함)을 중복 제거 후 합산한다.
        let mut active_sub_agents = 0usize;
        let mut counted_hc_addrs: HashSet<&str> = HashSet::new();
        for (idx, w) in all_workers.iter().enumerate() {
            if w.slot == LiveWorkerSlot::Lead {
                continue;
            }
            if matches!(w.status.as_deref(), Some("done" | "idle" | "error")) {
                continue;
            }
            let same_root = worker_roots[idx].as_deref() == Some(repo_key.as_str());
            let same_tag = !repo_name.is_empty() && w.repo_tag == repo_name;
            let owned_by_lead = worker_owner_address(w).is_some_and(|owner| {
                lead_addrs.contains(owner)
                    || snapshotter
                        .top_level_ancestor(owner)
                        .is_some_and(|top| lead_addrs.contains(top.as_str()))
            });
            if same_root || same_tag || owned_by_lead {
                active_sub_agents += 1;
                if is_hc_lead_addr(&w.address) {
                    counted_hc_addrs.insert(w.address.as_str());
                }
                if let Some(term) = w.terminal_address.as_deref().filter(|s| !s.is_empty()) {
                    counted_hc_addrs.insert(term);
                }
                // `sh` 래퍼(`agent=sh`) 내부에서 실행된 wrap 워커는 자기 호스트 터미널 주소가
                // `terminal_address`가 아닌 `owner_address`에 들어 있으므로 함께 중복 제거한다.
                if let Some(owner) = worker_owner_address(w) {
                    if !lead_addrs.contains(owner) {
                        counted_hc_addrs.insert(owner);
                    }
                }
            }
        }
        for child_addr in snapshotter.live_descendant_terminals(&lead_addrs) {
            if counted_hc_addrs.insert(child_addr) {
                active_sub_agents += 1;
            }
        }

        out.push(RepoWakeObservation {
            repo_key,
            repo_name,
            source_name,
            done,
            total,
            open_samples,
            active_sub_agents,
            live_lead,
        });
    }
    out
}

enum HcWakeSendResult {
    Sent(String),
    SkippedBlocked(String),
    Failed(String),
    TimedOut,
    ExecError(String),
}

/// `hc send` 직전 `hc get <addr> --json`으로 대화형 블록 상태를 재확인하고(TOCTOU 가드),
/// 전송 응답·오류의 블록 거절 여부도 함께 판정한다.
fn hc_send_wake_guarded(addr: &str, message: &str) -> HcWakeSendResult {
    if let Ok((true, get_out)) = run_capture(LEAD_HC_BIN, &["get", addr, "--json"], 3_000) {
        if let Some(status) = hc_get_blocked_reason(&get_out) {
            return HcWakeSendResult::SkippedBlocked(format!(
                "리드 터미널이 사용자 응답·권한 대기({status}) 상태라 깨우기 메시지를 보내지 않았습니다."
            ));
        }
    }
    match run_capture(LEAD_HC_BIN, &["send", addr, message, "--json"], 15_000) {
        Ok((true, out)) => {
            if let Ok(v) = serde_json::from_str::<Value>(&out) {
                if v.get("blocked").and_then(Value::as_bool) == Some(true) {
                    let trimmed = out.trim().to_string();
                    return HcWakeSendResult::SkippedBlocked(format!(
                        "리드 터미널이 대화형 대기 상태라 전송이 거절되었습니다: {trimmed}"
                    ));
                }
                if v.get("ok").and_then(Value::as_bool) == Some(false) {
                    let trimmed = out.trim().to_string();
                    if is_hc_send_blocked_refusal(&trimmed) {
                        return HcWakeSendResult::SkippedBlocked(format!(
                            "리드 터미널이 대화형 대기 상태라 전송이 거절되었습니다: {trimmed}"
                        ));
                    }
                    return HcWakeSendResult::Failed(trimmed);
                }
            }
            HcWakeSendResult::Sent(out)
        }
        Ok((false, out)) => {
            let trimmed = out.trim().to_string();
            if is_hc_send_blocked_refusal(&trimmed) {
                HcWakeSendResult::SkippedBlocked(format!(
                    "리드 터미널이 대화형 대기 상태라 전송이 거절되었습니다: {trimmed}"
                ))
            } else {
                HcWakeSendResult::Failed(trimmed)
            }
        }
        Err(e) if e.starts_with("timeout") => HcWakeSendResult::TimedOut,
        // OS/spawn 오류(Permission denied (os error 13), EACCES 등)는 블록 스킵이 아닌 Failed로 처리해 쿨다운·상한을 적용한다.
        Err(e) => HcWakeSendResult::ExecError(e),
    }
}

fn dispatch_wake_async(
    wake_mgr: Arc<WakeManager>,
    pending: PendingWake,
    activity: Arc<PollActivity>,
) {
    std::thread::spawn(move || {
        let (outcome, err_msg) = match hc_send_wake_guarded(&pending.lead_address, &pending.message)
        {
            HcWakeSendResult::Sent(_) => (WakeOutcome::Sent, None),
            HcWakeSendResult::SkippedBlocked(msg) => (WakeOutcome::SkippedBlocked, Some(msg)),
            HcWakeSendResult::Failed(out) => (WakeOutcome::Failed, Some(out)),
            HcWakeSendResult::TimedOut => (
                WakeOutcome::Failed,
                Some("리드 터미널이 입력 중(초안)이라 15초 안에 깨우지 못했습니다.".to_string()),
            ),
            HcWakeSendResult::ExecError(e) => (WakeOutcome::Failed, Some(e)),
        };
        wake_mgr.finish_wake(
            &pending.repo_key,
            &pending.lead_address,
            pending.mode,
            pending.reason,
            outcome,
            err_msg.clone(),
            now_ms(),
        );
        match outcome {
            WakeOutcome::Sent => {
                println!(
                    "[dg serve] auto-wake {} → {} (reason={}, remaining {}, attempt {}/{})",
                    pending.repo_name,
                    pending.lead_address,
                    pending.reason,
                    pending.remaining,
                    pending.attempt,
                    pending.max_consecutive
                );
            }
            WakeOutcome::SkippedBlocked => {
                eprintln!(
                    "[dg serve] auto-wake skipped (blocked) {} → {}: {}",
                    pending.repo_name,
                    pending.lead_address,
                    err_msg.as_deref().unwrap_or("blocked")
                );
            }
            WakeOutcome::Failed => {
                eprintln!(
                    "[dg serve] auto-wake failed {} → {}: {}",
                    pending.repo_name,
                    pending.lead_address,
                    err_msg.as_deref().unwrap_or("unknown")
                );
            }
        }
        activity.touch_http();
    });
}

fn decision_api_status_at(cfg_path: &Path, secrets_path: &Path) -> adapter::DecisionApiEffectiveStatus {
    let mut env = adapter::process_env_map();
    env.insert(
        adapter::DECISION_SECRETS_FILE_ENV.to_string(),
        secrets_path.to_string_lossy().into_owned(),
    );
    let persisted = adapter::load_decision_api_persisted_at(cfg_path);
    adapter::resolve_decision_api_status(&env, &persisted)
}

fn handle_decision_api_config_get(stream: &mut TcpStream, cfg_path: &Path, secrets_path: &Path) {
    let status = decision_api_status_at(cfg_path, secrets_path);
    write_json_response(
        stream,
        "200 OK",
        json!({ "ok": true, "decision_api": status }).to_string(),
    );
}

fn handle_decision_api_config_post(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    req: &HttpRequest,
    port: u16,
    activity: &Arc<PollActivity>,
    cfg_path: &Path,
    secrets_path: &Path,
) {
    if !is_local_json_write(req, port) {
        write_json_response(
            stream,
            "403 Forbidden",
            json!({"error": "local JSON request required"}).to_string(),
        );
        return;
    }
    let Some(body) = read_body(reader, req, MAX_TODO_LOCATION_BODY) else {
        write_json_response(
            stream,
            "400 Bad Request",
            json!({"error": "body required"}).to_string(),
        );
        return;
    };
    let Ok(v) = serde_json::from_str::<Value>(&body) else {
        write_json_response(
            stream,
            "400 Bad Request",
            json!({"error": "invalid JSON body"}).to_string(),
        );
        return;
    };
    let Some(obj) = v.as_object() else {
        write_json_response(
            stream,
            "400 Bad Request",
            json!({"error": "JSON object required"}).to_string(),
        );
        return;
    };

    if obj.get("reset").and_then(Value::as_bool) == Some(true) {
        if let Err(msg) = adapter::reset_decision_api_persisted_at(cfg_path) {
            write_json_response(
                stream,
                "500 Internal Server Error",
                json!({"error": msg}).to_string(),
            );
            return;
        }
        activity.touch_http();
        let status = decision_api_status_at(cfg_path, secrets_path);
        write_json_response(
            stream,
            "200 OK",
            json!({ "ok": true, "reset": true, "decision_api": status }).to_string(),
        );
        return;
    }

    // 선택적 API 키 쓰기 전용 필드 — 오직 chmod 600 secrets.env에만 저장하며 응답·로그에 절대 노출하지 않는다.
    let primary_api_key = match obj.get("primary_api_key") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() { None } else { Some(t.to_string()) }
        }
        _ => {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": "primary_api_key must be a string"}).to_string(),
            );
            return;
        }
    };
    let fallback_api_key = match obj.get("fallback_api_key") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => {
            let t = s.trim();
            if t.is_empty() { None } else { Some(t.to_string()) }
        }
        _ => {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": "fallback_api_key must be a string"}).to_string(),
            );
            return;
        }
    };
    let clear_primary = obj.get("clear_primary_api_key").and_then(Value::as_bool).unwrap_or(false);
    let clear_fallback = obj.get("clear_fallback_api_key").and_then(Value::as_bool).unwrap_or(false);
    let wants_secret_update =
        primary_api_key.is_some() || fallback_api_key.is_some() || clear_primary || clear_fallback;

    let mut next = adapter::load_decision_api_persisted_at(cfg_path);
    next.updated_at_ms = None;
    let mut has_config_field = false;

    if let Some(raw_mode) = obj.get("mode") {
        has_config_field = true;
        let Some(s) = raw_mode.as_str() else {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": "mode must be off|shadow|on"}).to_string(),
            );
            return;
        };
        let Some(parsed) = DecisionApiMode::parse(&s.trim().to_ascii_lowercase()) else {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": format!("invalid mode \"{s}\" (allowed: off|shadow|on)")}).to_string(),
            );
            return;
        };
        next.mode = Some(parsed);
    }

    if let Some(raw_model) = obj.get("model") {
        has_config_field = true;
        let Some(s) = raw_model.as_str() else {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": "model must be a string"}).to_string(),
            );
            return;
        };
        let trimmed = s.trim();
        next.model = if trimmed.is_empty() { None } else { Some(trimmed.to_string()) };
    }

    if let Some(raw_fb_enabled) = obj.get("fallback_enabled") {
        has_config_field = true;
        let Some(b) = raw_fb_enabled.as_bool() else {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": "fallback_enabled must be boolean"}).to_string(),
            );
            return;
        };
        next.fallback_enabled = Some(b);
    }

    if let Some(raw_fb_model) = obj.get("fallback_model") {
        has_config_field = true;
        let Some(s) = raw_fb_model.as_str() else {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": "fallback_model must be a string"}).to_string(),
            );
            return;
        };
        let trimmed = s.trim();
        next.fallback_model = if trimmed.is_empty() { None } else { Some(trimmed.to_string()) };
    }

    if let Some(raw_timeout) = obj.get("timeout_ms") {
        has_config_field = true;
        let parsed_t = raw_timeout
            .as_u64()
            .or_else(|| raw_timeout.as_str().and_then(|s| s.trim().parse::<u64>().ok()));
        let Some(t) = parsed_t else {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": "timeout_ms must be a positive integer"}).to_string(),
            );
            return;
        };
        next.timeout_ms = Some(t);
    }

    if has_config_field {
        if let Err(msg) = adapter::validate_decision_api_persisted(&next) {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": msg}).to_string(),
            );
            return;
        }
    }

    if wants_secret_update {
        if let Err(msg) = adapter::upsert_decision_api_secrets_at(
            secrets_path,
            primary_api_key.as_deref(),
            fallback_api_key.as_deref(),
            clear_primary,
            clear_fallback,
        ) {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": msg}).to_string(),
            );
            return;
        }
    }

    if has_config_field {
        if let Err(msg) = adapter::save_decision_api_persisted_at(cfg_path, &next) {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": msg}).to_string(),
            );
            return;
        }
    }

    activity.touch_http();
    let status = decision_api_status_at(cfg_path, secrets_path);
    write_json_response(
        stream,
        "200 OK",
        json!({ "ok": true, "decision_api": status }).to_string(),
    );
}

fn handle_wake_toggle(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    req: &HttpRequest,
    port: u16,
    wake_mgr: &Arc<WakeManager>,
    activity: &Arc<PollActivity>,
) {
    if !is_local_json_write(req, port) {
        write_json_response(
            stream,
            "403 Forbidden",
            json!({"error": "local JSON request required"}).to_string(),
        );
        return;
    }
    let Some(body) = read_body(reader, req, MAX_TODO_LOCATION_BODY) else {
        write_json_response(
            stream,
            "400 Bad Request",
            json!({"error": "body required"}).to_string(),
        );
        return;
    };
    let parsed: Result<Value, _> = serde_json::from_str(&body);
    let fields = parsed.ok().and_then(|v| {
        Some((
            v.get("repo")?.as_str()?.to_string(),
            v.get("enabled")?.as_bool()?,
        ))
    });
    let Some((raw_repo, enabled)) = fields else {
        write_json_response(
            stream,
            "400 Bad Request",
            json!({"error": "repo (string) and enabled (bool) fields required"}).to_string(),
        );
        return;
    };
    match validate_tasks_repo(&raw_repo) {
        Ok(root) => {
            let repo_key = root.to_string_lossy().into_owned();
            let res = wake_mgr.set_enabled(&repo_key, enabled);
            activity.touch_http();
            write_json_response(
                stream,
                "200 OK",
                json!({"ok": true, "wake": res}).to_string(),
            );
        }
        Err(msg) => write_json_response(
            stream,
            "400 Bad Request",
            json!({"error": msg}).to_string(),
        ),
    }
}

fn handle_wake_now(
    stream: &mut TcpStream,
    reader: &mut BufReader<TcpStream>,
    req: &HttpRequest,
    port: u16,
    shared_json: &Arc<Mutex<String>>,
    wake_mgr: &Arc<WakeManager>,
    activity: &Arc<PollActivity>,
) {
    if !is_local_json_write(req, port) {
        write_json_response(
            stream,
            "403 Forbidden",
            json!({"error": "local JSON request required"}).to_string(),
        );
        return;
    }
    let Some(body) = read_body(reader, req, MAX_TODO_LOCATION_BODY) else {
        write_json_response(
            stream,
            "400 Bad Request",
            json!({"error": "body required"}).to_string(),
        );
        return;
    };
    let parsed: Result<Value, _> = serde_json::from_str(&body);
    let fields = parsed.ok().and_then(|v| {
        Some((
            v.get("repo")?.as_str()?.to_string(),
            v.get("addr").and_then(Value::as_str).map(str::to_string),
            v.get("force").and_then(Value::as_bool).unwrap_or(false),
        ))
    });
    let Some((raw_repo, explicit_addr, force)) = fields else {
        write_json_response(
            stream,
            "400 Bad Request",
            json!({"error": "repo field required"}).to_string(),
        );
        return;
    };
    let root = match validate_tasks_repo(&raw_repo) {
        Ok(r) => r,
        Err(msg) => {
            write_json_response(
                stream,
                "400 Bad Request",
                json!({"error": msg}).to_string(),
            );
            return;
        }
    };
    let allowed_leads = lead_addresses(shared_json);
    if let Some(ref addr) = explicit_addr {
        if !lead_addr_allowed(addr, &allowed_leads) {
            write_json_response(
                stream,
                "403 Forbidden",
                json!({"error": "addr is not a live lead"}).to_string(),
            );
            return;
        }
    }
    let repo_key = root.to_string_lossy().into_owned();
    let pending = match wake_mgr.begin_manual_wake(&repo_key, explicit_addr.as_deref(), force) {
        Ok(p) => p,
        Err((code, msg)) => {
            write_json_response(
                stream,
                "200 OK",
                json!({"ok": false, "code": code, "error": msg}).to_string(),
            );
            return;
        }
    };
    if !lead_addr_allowed(&pending.lead_address, &allowed_leads) {
        wake_mgr.finish_wake(
            &pending.repo_key,
            &pending.lead_address,
            "manual",
            pending.reason,
            WakeOutcome::Failed,
            Some("대상 리드가 현재 활성 리드 목록에 없습니다.".to_string()),
            now_ms(),
        );
        write_json_response(
            stream,
            "403 Forbidden",
            json!({"ok": false, "error": "target addr is not a live lead"}).to_string(),
        );
        return;
    }
    match hc_send_wake_guarded(&pending.lead_address, &pending.message) {
        HcWakeSendResult::Sent(out) => {
            wake_mgr.finish_wake(
                &pending.repo_key,
                &pending.lead_address,
                "manual",
                pending.reason,
                WakeOutcome::Sent,
                None,
                now_ms(),
            );
            activity.touch_http();
            write_json_response(
                stream,
                "200 OK",
                json!({
                    "ok": true,
                    "addr": pending.lead_address,
                    "reason": pending.reason,
                    "remaining": pending.remaining,
                    "result": out.trim(),
                })
                .to_string(),
            );
        }
        HcWakeSendResult::SkippedBlocked(err) => {
            wake_mgr.finish_wake(
                &pending.repo_key,
                &pending.lead_address,
                "manual",
                pending.reason,
                WakeOutcome::SkippedBlocked,
                Some(err.clone()),
                now_ms(),
            );
            activity.touch_http();
            write_json_response(
                stream,
                "200 OK",
                json!({"ok": false, "code": "blocked", "addr": pending.lead_address, "error": err})
                    .to_string(),
            );
        }
        HcWakeSendResult::Failed(err) => {
            wake_mgr.finish_wake(
                &pending.repo_key,
                &pending.lead_address,
                "manual",
                pending.reason,
                WakeOutcome::Failed,
                Some(err.clone()),
                now_ms(),
            );
            activity.touch_http();
            write_json_response(
                stream,
                "200 OK",
                json!({"ok": false, "addr": pending.lead_address, "error": err}).to_string(),
            );
        }
        HcWakeSendResult::TimedOut => {
            let err = "리드 터미널이 입력 중(초안)이라 15초 안에 전송하지 못했습니다. 잠시 후 다시 시도하세요.".to_string();
            wake_mgr.finish_wake(
                &pending.repo_key,
                &pending.lead_address,
                "manual",
                pending.reason,
                WakeOutcome::Failed,
                Some(err.clone()),
                now_ms(),
            );
            activity.touch_http();
            write_json_response(
                stream,
                "200 OK",
                json!({"ok": false, "addr": pending.lead_address, "error": err}).to_string(),
            );
        }
        HcWakeSendResult::ExecError(e) => {
            wake_mgr.finish_wake(
                &pending.repo_key,
                &pending.lead_address,
                "manual",
                pending.reason,
                WakeOutcome::Failed,
                Some(e.clone()),
                now_ms(),
            );
            activity.touch_http();
            write_json_response(
                stream,
                "502 Bad Gateway",
                json!({"ok": false, "error": e}).to_string(),
            );
        }
    }
}

struct HttpRequest {
    method: String,
    path: String,
    query: Option<String>,
    headers: Vec<(String, String)>,
}

impl HttpRequest {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    fn header_count(&self, name: &str) -> usize {
        self.headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case(name))
            .count()
    }
}

/// 요청줄 + 헤더까지만 읽는다(본문은 `read_body`로). GET/POST 외에는 None.
/// 요청 첫 줄·헤더를 읽지 못한 사유. 405 응답과 함께 한 줄 로그로 남긴다.
/// 헤더는 **이름까지만** 담는다 — 값(JWT·쿠키)은 로그에 절대 쓰지 않는다.
#[derive(Debug)]
struct RequestReadFail {
    reason: String,
    /// 받은 요청 첫 줄(120자로 제한). 첫 줄을 못 읽으면 None.
    first_line: Option<String>,
    header_names: Vec<String>,
    read_bytes: usize,
}

impl RequestReadFail {
    fn new() -> Self {
        Self { reason: String::new(), first_line: None, header_names: Vec::new(), read_bytes: 0 }
    }

    fn set_reason(&mut self, reason: impl Into<String>) {
        self.reason = reason.into();
    }

    /// 405가 나온 이유를 한 줄로 — 실제로 서버에 무엇이 도착했는지 추적하는 유일한 단서다.
    fn log_line(&self, peer: Option<String>, elapsed_ms: u128) -> String {
        format!(
            "[dg serve] 405 request-read failed: reason=\"{}\" first_line={:?} headers_read=[{}] bytes_read={} peer={} elapsed_ms={}",
            self.reason,
            self.first_line,
            self.header_names.join(","),
            self.read_bytes,
            peer.unwrap_or_else(|| "?".to_string()),
            elapsed_ms
        )
    }
}

/// 읽기 오류의 종류를 사람이 읽을 수 있게 — UTF-8 불가·시간 초과는 흔한 원인이라 따로 표시한다.
fn io_read_reason(e: &std::io::Error) -> String {
    use std::io::ErrorKind;
    // raw_os_error를 함께 남긴다 — macOS는 read 경합에서 ECONNRESET 대신 EPROTOTYPE(41)·EBADF(9)
    // 같은 매핑 안 된 errno를 돌려주는 경우가 있어 kind만으론 원인이 “Uncategorized”로 뭉개진다.
    let errno = e.raw_os_error().map(|n| format!(" (errno {n})")).unwrap_or_default();
    match e.kind() {
        ErrorKind::InvalidData => format!("io InvalidData (non-UTF-8 bytes in request head){errno}"),
        ErrorKind::TimedOut | ErrorKind::WouldBlock => format!("io timeout waiting for request bytes{errno}"),
        ErrorKind::ConnectionReset => format!("io ConnectionReset{errno}"),
        other => format!("io {other:?}{errno}"),
    }
}

/// 서버가 목표로 하는 열린 파일(소켓 포함) 한도. 연결마다 소켓 본체 + 읽기용 복제 2개를 쓰고
/// SSE 스트림은 연결이 오래 살므로 launchd 기본 상한(256)으로는 오래 떠 있으면 바닥난다 —
/// 한도에 닿으면 새 연결의 소켓 복제가 즉시 실패해 외부 요청이 전부 405가 된다.
const NOFILE_TARGET: u64 = 65536;

/// 올릴 소프트 한도. 경계(hard) 한도가 유한하면 그와 목표 중 작은 값, 이미 충분하면 None(유지).
fn desired_nofile_soft(cur: u64, hard: Option<u64>) -> Option<u64> {
    let cap = hard.map_or(NOFILE_TARGET, |h| h.min(NOFILE_TARGET));
    (cur < cap).then_some(cap)
}

/// 열린 파일 수가 한도의 70% 이상인가 — 이 구간부터 새 연결이 무작위로 405가 되기 시작한다.
fn fd_pressure(open: u64, soft: u64) -> bool {
    soft > 0 && open * 10 >= soft * 7
}

/// 이 프로세스가 현재 열고 있는 파일(소켓·파이프 포함) 수. `/dev/fd`가 없으면 None.
fn open_fd_count() -> Option<u64> {
    let entries = std::fs::read_dir("/dev/fd").ok()?;
    Some(entries.filter_map(Result::ok).count() as u64)
}

#[cfg(unix)]
fn current_nofile_soft() -> Option<u64> {
    unsafe {
        let mut rl: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) != 0 {
            return None;
        }
        Some(rl.rlim_cur as u64)
    }
}

#[cfg(not(unix))]
fn current_nofile_soft() -> Option<u64> {
    None
}

/// 소프트 한도를 [`desired_nofile_soft`]만큼 올린다. (변경 전, 변경 후) — 실패해도 서버는 계속 뜬다.
#[cfg(unix)]
fn raise_nofile_limit() -> (u64, u64) {
    let before = current_nofile_soft().unwrap_or(0);
    unsafe {
        let mut rl: libc::rlimit = std::mem::zeroed();
        if libc::getrlimit(libc::RLIMIT_NOFILE, &mut rl) == 0 {
            let hard = if rl.rlim_max as u64 == libc::RLIM_INFINITY as u64 {
                None
            } else {
                Some(rl.rlim_max as u64)
            };
            if let Some(target) = desired_nofile_soft(rl.rlim_cur as u64, hard) {
                rl.rlim_cur = target as libc::rlim_t;
                let _ = libc::setrlimit(libc::RLIMIT_NOFILE, &rl);
            }
        }
    }
    (before, current_nofile_soft().unwrap_or(before))
}

#[cfg(not(unix))]
fn raise_nofile_limit() -> (u64, u64) {
    (0, 0)
}

/// 첫 줄·헤더를 읽고, 실패 시 사유를 돌려준다.
fn read_request_target_diag(
    stream: &mut TcpStream,
) -> Result<(HttpRequest, BufReader<TcpStream>), RequestReadFail> {
    let mut fail = RequestReadFail::new();
    // 소켓 복제는 파일 디스크립터를 하나 더 쓴다 — 프로세스 FD 한도(launchd 기본 256)에 걸리면 여기서 즉시 실패한다.
    let cloned = stream.try_clone().map_err(|e| {
        let mut f = RequestReadFail::new();
        f.set_reason(format!("socket clone failed: {e} (open FD limit?)"));
        f
    })?;
    let mut reader = BufReader::new(cloned);
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => {
            fail.set_reason("eof before request line");
            return Err(fail);
        }
        Ok(n) => fail.read_bytes = n,
        Err(e) => {
            fail.set_reason(format!("{} (request line)", io_read_reason(&e)));
            return Err(fail);
        }
    }
    let shown: String = line.trim_end().chars().take(120).collect();
    fail.first_line = Some(shown);
    let mut parts = line.split_whitespace();
    let Some(method) = parts.next() else {
        fail.set_reason("empty request line");
        return Err(fail);
    };
    if method != "GET" && method != "POST" {
        fail.set_reason(format!("unsupported method {method}"));
        return Err(fail);
    }
    let method = method.to_string();
    let Some(target) = parts.next() else {
        fail.set_reason("missing request target");
        return Err(fail);
    };
    let mut split = target.splitn(2, '?');
    let path = match split.next() {
        Some(p) => p.to_string(),
        None => {
            fail.set_reason("empty request target");
            return Err(fail);
        }
    };
    let query = split.next().map(str::to_string);
    let mut headers = Vec::new();
    let mut saw_end = false;
    for _ in 0..128 {
        let mut h = String::new();
        match reader.read_line(&mut h) {
            Ok(0) => {
                saw_end = true;
                break;
            }
            Ok(n) => fail.read_bytes += n,
            Err(e) => {
                fail.set_reason(format!(
                    "{} (after {} header lines)",
                    io_read_reason(&e),
                    headers.len()
                ));
                return Err(fail);
            }
        }
        let h = h.trim_end().to_string();
        if h.is_empty() {
            saw_end = true;
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let name = k.trim().to_string();
            // 이름은 진단용으로 상한까지만, 값은 저장조차 하지 않는다.
            if fail.header_names.len() < 48 {
                fail.header_names.push(name.clone());
            }
            headers.push((name, v.trim().to_string()));
        }
    }
    if !saw_end {
        fail.set_reason("header lines exceed 128");
        return Err(fail);
    }
    Ok((HttpRequest { method, path, query, headers }, reader))
}

/// Content-Length 본문(상한 초과 시 None). 짧은 JSON 하나만 받는다.
fn read_body(reader: &mut BufReader<TcpStream>, req: &HttpRequest, cap: usize) -> Option<String> {
    let len: usize = req.header("Content-Length")?.trim().parse().ok()?;
    if len > cap {
        return None;
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    Some(String::from_utf8_lossy(&buf).into_owned())
}

/// 리드 콘솔 — 출력 읽기(`hc read`)·지시 전송(`hc send`)·첨부(`hc put`).
/// 대상은 스냅숏의 리드 후보 주소(leads/lead)로만 제한하고, 쓰기는 localhost 요청만 허용한다.
const MAX_LEAD_TEXT: usize = 4000;
const MAX_LEAD_ATTACH: usize = 10 * 1024 * 1024;
const LEAD_SCREEN_MAX_LINES: usize = 500;
const LEAD_HC_BIN: &str = "hc";

/// 스냅숏 JSON에서 리드 후보 주소 목록. 파싱 실패는 빈 목록(=전부 거절).
fn lead_addresses(shared_json: &Arc<Mutex<String>>) -> Vec<String> {
    let text = shared_json.lock().map(|g| g.clone()).unwrap_or_default();
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return Vec::new() };
    let mut out: Vec<String> = Vec::new();
    if let Some(l) = v.get("lead").and_then(|l| l.get("address")).and_then(Value::as_str) {
        out.push(l.to_string());
    }
    if let Some(arr) = v.get("leads").and_then(Value::as_array) {
        for l in arr {
            if let Some(a) = l.get("address").and_then(Value::as_str) {
                if !out.iter().any(|x| x == a) {
                    out.push(a.to_string());
                }
            }
        }
    }
    out
}

fn lead_addr_allowed(addr: &str, allowed: &[String]) -> bool {
    !addr.is_empty() && addr.len() <= 32 && addr.chars().all(|c| c.is_ascii_alphanumeric() || c == '/' || c == '_') && allowed.iter().any(|a| a == addr)
}

/// 자식 프로세스 실행 — stdout+stderr를 합쳐 돌려주고 데드라인 경과 시 kill. 셸을 거치지 않는다.
fn run_capture(file: &str, args: &[&str], timeout_ms: u64) -> Result<(bool, String), String> {
    use std::io::Read;
    let mut child = std::process::Command::new(file)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("{file} 실행 실패: {e}"))?;
    let mut out = child.stdout.take().ok_or("stdout pipe unavailable")?;
    let mut err = child.stderr.take().ok_or("stderr pipe unavailable")?;
    let reader = std::thread::spawn(move || {
        let mut a = Vec::new();
        let _ = out.read_to_end(&mut a);
        let mut b = Vec::new();
        let _ = err.read_to_end(&mut b);
        if b.is_empty() { a } else { let mut v = a; v.extend_from_slice(b"\n"); v.extend_from_slice(&b); v }
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(timeout_ms.max(1));
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if std::time::Instant::now() < deadline => std::thread::sleep(std::time::Duration::from_millis(10)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("timeout after {timeout_ms}ms"));
            }
        }
    };
    let text = String::from_utf8_lossy(&reader.join().unwrap_or_default()).into_owned();
    Ok((status.success(), text))
}

fn read_body_bytes(reader: &mut BufReader<TcpStream>, req: &HttpRequest, cap: usize) -> Option<Vec<u8>> {
    let len: usize = req.header("Content-Length")?.trim().parse().ok()?;
    if len > cap {
        return None;
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).ok()?;
    Some(buf)
}

/// 첨부 파일명 정리 — 경로 구성요소·제어문자 제거, 빈 이름·너무 긴 이름은 거절. 확장자는 보존(.png 등).
fn sanitize_attach_name(raw: &str) -> Option<String> {
    let base = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = base.chars().filter(|c| !c.is_control() && *c != '\\').take(120).collect();
    let s = cleaned.trim();
    if s.is_empty() { None } else { Some(s.to_string()) }
}

fn handle_lead_screen(stream: &mut TcpStream, req: &HttpRequest, shared_json: &Arc<Mutex<String>>) {
    let allowed = lead_addresses(shared_json);
    let Some(addr) = query_param(req.query.as_deref(), "addr") else {
        write_json_response(stream, "400 Bad Request", json!({"error": "addr query param required"}).to_string());
        return;
    };
    if !lead_addr_allowed(&addr, &allowed) {
        write_json_response(stream, "403 Forbidden", json!({"error": "addr is not a lead"}).to_string());
        return;
    }
    let lines = query_param(req.query.as_deref(), "lines").and_then(|l| l.parse::<usize>().ok()).unwrap_or(200).min(LEAD_SCREEN_MAX_LINES);
    let lines_s = lines.to_string();
    match run_capture(LEAD_HC_BIN, &["read", &addr, "--lines", &lines_s, "--json"], 8000) {
        Ok((true, text)) => {
            let parsed: Result<Value, _> = serde_json::from_str(&text);
            let body = match parsed {
                Ok(v) => json!({"addr": addr, "text": v.get("text").and_then(Value::as_str).unwrap_or(&text), "complete": v.get("complete").and_then(Value::as_bool).unwrap_or(true)}),
                Err(_) => json!({"addr": addr, "text": text, "complete": true}),
            };
            write_json_response(stream, "200 OK", body.to_string());
        }
        Ok((false, text)) => write_json_response(stream, "502 Bad Gateway", json!({"error": text.trim().lines().last().unwrap_or("hc read failed")}).to_string()),
        Err(e) => write_json_response(stream, "504 Gateway Timeout", json!({"error": e}).to_string()),
    }
}

/// 알림 편지함 — 대시보드가 `hc send`를 낼 때 쓰는 **자기 터미널**(환경 `HC_TERMINAL_ID`, 없으면 이름 `user-console`)의
/// 화면을 그대로 돌려준다. 리드·워커의 보고(`<hc from="…">…</hc>`)가 이 터미널에 쌓인다. 읽기 전용, 주소 고정.
fn notify_inbox_addr() -> Option<String> {
    if let Ok(a) = std::env::var("HC_TERMINAL_ID") {
        let a = a.trim().to_string();
        if !a.is_empty() {
            return Some(a);
        }
    }
    // 호출은 웹의 3초 폴링 1회뿐이고 hc ls는 가볍어 캐시 없이 조회한다.
    let found = run_capture(LEAD_HC_BIN, &["ls", "--json"], 4000).ok().and_then(|(ok, text)| {
        if !ok {
            return None;
        }
        let v: Value = serde_json::from_str(&text).ok()?;
        v.get("terminals")?
            .as_array()?
            .iter()
            .find(|t| t.get("name").and_then(Value::as_str) == Some("user-console"))
            .and_then(|t| t.get("address").and_then(Value::as_str))
            .map(str::to_string)
    });
    found
}

fn handle_notify_inbox(stream: &mut TcpStream) {
    let Some(addr) = notify_inbox_addr() else {
        write_json_response(stream, "200 OK", json!({"addr": null, "text": "", "note": "no console terminal (HC_TERMINAL_ID unset, user-console not found)"}).to_string());
        return;
    };
    match run_capture(LEAD_HC_BIN, &["read", &addr, "--lines", "120", "--json"], 8000) {
        Ok((true, text)) => {
            let parsed: Result<Value, _> = serde_json::from_str(&text);
            let body = match parsed {
                Ok(v) => json!({"addr": addr, "text": v.get("text").and_then(Value::as_str).unwrap_or(&text)}),
                Err(_) => json!({"addr": addr, "text": text}),
            };
            write_json_response(stream, "200 OK", body.to_string());
        }
        Ok((false, text)) => write_json_response(stream, "200 OK", json!({"addr": addr, "text": "", "error": text.trim().lines().last().unwrap_or("hc read failed")}).to_string()),
        Err(e) => write_json_response(stream, "200 OK", json!({"addr": addr, "text": "", "error": e}).to_string()),
    }
}

fn handle_lead_send(stream: &mut TcpStream, reader: &mut BufReader<TcpStream>, req: &HttpRequest, port: u16, shared_json: &Arc<Mutex<String>>) {
    if !is_local_json_write(req, port) {
        write_json_response(stream, "403 Forbidden", json!({"error": "local JSON request required"}).to_string());
        return;
    }
    let Some(body) = read_body(reader, req, MAX_LEAD_TEXT * 6 + 1024) else {
        write_json_response(stream, "400 Bad Request", json!({"error": "body required"}).to_string());
        return;
    };
    let parsed: Result<Value, _> = serde_json::from_str(&body);
    let fields = parsed.ok().and_then(|v| Some((v.get("addr")?.as_str()?.to_string(), v.get("text")?.as_str()?.to_string())));
    let Some((addr, text)) = fields else {
        write_json_response(stream, "400 Bad Request", json!({"error": "addr and text fields required"}).to_string());
        return;
    };
    let text = text.trim().to_string();
    if text.is_empty() || text.chars().count() > MAX_LEAD_TEXT {
        write_json_response(stream, "400 Bad Request", json!({"error": format!("text must be 1..{MAX_LEAD_TEXT} chars")}).to_string());
        return;
    }
    if !lead_addr_allowed(&addr, &lead_addresses(shared_json)) {
        write_json_response(stream, "403 Forbidden", json!({"error": "addr is not a lead"}).to_string());
        return;
    }
    // hc send는 사람의 미완성 초록을 기다릴 수 있다(draft_wait 기본 60s). 15초 넘게 막히면 보류로 알린다.
    match run_capture(LEAD_HC_BIN, &["send", &addr, &text, "--json"], 15_000) {
        Ok((true, out)) => write_json_response(stream, "200 OK", json!({"ok": true, "addr": addr, "result": out.trim()}).to_string()),
        Ok((false, out)) => write_json_response(stream, "200 OK", json!({"ok": false, "addr": addr, "error": out.trim()}).to_string()),
        Err(e) if e.starts_with("timeout") => write_json_response(stream, "200 OK", json!({"ok": false, "addr": addr, "error": "리드 터미널이 입력 중(초안)이라 15초 안에 전송하지 못했습니다. 잠시 후 다시 보내세요."}).to_string()),
        Err(e) => write_json_response(stream, "502 Bad Gateway", json!({"ok": false, "error": e}).to_string()),
    }
}

fn handle_lead_attach(stream: &mut TcpStream, reader: &mut BufReader<TcpStream>, req: &HttpRequest, port: u16, shared_json: &Arc<Mutex<String>>) {
    if !is_local_write(req, port) {
        write_json_response(stream, "403 Forbidden", json!({"error": "local request required"}).to_string());
        return;
    }
    let (Some(addr), Some(name)) = (query_param(req.query.as_deref(), "addr"), query_param(req.query.as_deref(), "name").and_then(|n| sanitize_attach_name(&n))) else {
        write_json_response(stream, "400 Bad Request", json!({"error": "addr and name query params required"}).to_string());
        return;
    };
    if !lead_addr_allowed(&addr, &lead_addresses(shared_json)) {
        write_json_response(stream, "403 Forbidden", json!({"error": "addr is not a lead"}).to_string());
        return;
    }
    let Some(bytes) = read_body_bytes(reader, req, MAX_LEAD_ATTACH) else {
        write_json_response(stream, "400 Bad Request", json!({"error": format!("body required, up to {MAX_LEAD_ATTACH} bytes")}).to_string());
        return;
    };
    // 임시 파일 → hc put(터미널 옆 herdr 상태 디렉터리에 착륙) → 임시 파일 삭제.
    let tmp_dir = std::env::temp_dir().join(format!("dgate-attach-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0)));
    let tmp = tmp_dir.join(&name);
    let prep = std::fs::create_dir_all(&tmp_dir).and_then(|_| std::fs::write(&tmp, &bytes)).map_err(|e| e.to_string());
    let outcome = match prep {
        Err(e) => Err(e),
        Ok(()) => {
            let tmp_s = tmp.to_string_lossy().into_owned();
            let r = run_capture(LEAD_HC_BIN, &["put", &addr, &tmp_s, "--json"], 20_000);
            let _ = std::fs::remove_dir_all(&tmp_dir);
            r
        }
    };
    match outcome {
        Ok((true, out)) => {
            let parsed: Result<Value, _> = serde_json::from_str(&out);
            let path = parsed.ok().and_then(|v| v.get("path").and_then(Value::as_str).map(str::to_string));
            write_json_response(stream, "200 OK", json!({"ok": true, "addr": addr, "name": name, "bytes": bytes.len(), "path": path, "result": out.trim()}).to_string());
        }
        Ok((false, out)) => write_json_response(stream, "200 OK", json!({"ok": false, "error": out.trim()}).to_string()),
        Err(e) => write_json_response(stream, "502 Bad Gateway", json!({"ok": false, "error": e}).to_string()),
    }
}

/// 외부 공개 오리진(`--public-origin`, 예 `https://dg.example.com`) — Cloudflare Tunnel처럼 역방향 프록시로
/// 들어올 때 Host/Origin이 localhost가 아니다. 이 목록의 Host·Origin은 localhost와 동등하게 쓰기를 허용한다.
/// JSON 본문 요구는 그대로라 다른 사이트의 폼/단순 요청으로는 보낼 수 없다(프리플라이트에 CORS 응답 없음).
static PUBLIC_ORIGINS: OnceLock<Vec<String>> = OnceLock::new();

fn normalize_origin(raw: &str) -> Option<String> {
    let o = raw.trim().trim_end_matches('/').to_ascii_lowercase();
    if o.is_empty() { None } else { Some(o) }
}

fn set_public_origins(raw: Option<&str>) -> Vec<String> {
    let list: Vec<String> = raw
        .map(|r| r.split(',').filter_map(normalize_origin).collect())
        .unwrap_or_default();
    // 이미 초기화돼 있으면(테스트 등) 그대로 둔다.
    let _ = PUBLIC_ORIGINS.set(list.clone());
    PUBLIC_ORIGINS.get().cloned().unwrap_or_default()
}

fn public_origin_matcher(value: &str, port: u16) -> bool {
    let v = value.trim().trim_end_matches('/').to_ascii_lowercase();
    PUBLIC_ORIGINS.get().is_some_and(|list| {
        list.iter().any(|o| {
            // Origin은 전체 비교, Host는 스킴 떼고 비교(포트가 생략된 Host도 인정).
            o == &v
                || o.strip_prefix("https://").or_else(|| o.strip_prefix("http://")) == Some(v.as_str())
                || o.strip_prefix("https://").or_else(|| o.strip_prefix("http://")).is_some_and(|h| v == format!("{h}:{port}"))
        })
    })
}

/// 쓰기 요청의 CSRF 방어 — JSON 본문(폼으로는 보낼 수 없음) + localhost/공개 오리진 Host + (있으면) 같은 오리진.
fn is_local_json_write(req: &HttpRequest, port: u16) -> bool {
    req.header("Content-Type").map(|v| v.to_ascii_lowercase().starts_with("application/json")).unwrap_or(false)
        && is_local_write(req, port)
}

/// 쓰기 요청의 2차 방어 — localhost Host + (있으면) 같은 오리진. Content-Type은 보지 않는다(첨부는 바이너리).
fn is_local_write(req: &HttpRequest, port: u16) -> bool {
    if req.header_count("Host") != 1 || req.header_count("Origin") > 1 {
        return false;
    }
    let host_ok = req
        .header("Host")
        .map(|h| is_loopback_host(h, port) || public_origin_matcher(h, port))
        .unwrap_or(false);
    let origin_ok = req
        .header("Origin")
        .map(|o| is_loopback_origin(o, port) || public_origin_matcher(o, port))
        .unwrap_or(true);
    host_ok && origin_ok
}

/// `%XX` 및 `+` 를 디코드한다(경로에 공백·한글이 들어와도 안전).
fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).ok();
                match hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    Some(b) => {
                        out.push(b);
                        i += 2;
                    }
                    None => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: Option<&str>, key: &str) -> Option<String> {
    let query = query?;
    query
        .split('&')
        .find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == key).then(|| percent_decode(v))
        })
}

fn write_json_response(stream: &mut TcpStream, status: &str, body: String) {
    let header = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json; charset=utf-8\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(header.as_bytes());
    let _ = stream.write_all(body.as_bytes());
}

fn handle_client(
    mut stream: TcpStream,
    shared_json: Arc<Mutex<String>>,
    footprint_full: Arc<Mutex<Option<FootprintSnapshot>>>,
    scan_kick: ScanKick,
    activity: Arc<PollActivity>,
    cf_access: Option<Arc<CfAccessVerifier>>,
    wake_mgr: Arc<WakeManager>,
    poll_ms: u64,
    port: u16,
) {
    activity.touch_http();
    let started = std::time::Instant::now();
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    // 첫 줄·헤더를 읽지 못하면 405 — 원인을 한 줄 남긴다(어떤 요청이 와도 405가 반복되면 이 로그가 유일한 단서).
    let (req, mut reader) = match read_request_target_diag(&mut stream) {
        Ok(parsed) => parsed,
        Err(fail) => {
            let peer = stream.peer_addr().map(|a| a.to_string()).ok();
            eprintln!("{}", fail.log_line(peer, started.elapsed().as_millis()));
            let _ = stream.write_all(
                b"HTTP/1.1 405 Method Not Allowed\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
            return;
        }
    };
    // Cloudflare Access 이중 검증 — 활성화 시 프록시·외부 Host의 모든 GET/SSE/POST에 RS256 JWT 강제.
    if let Some(ref verifier) = cf_access {
        if let Err(deny) = verifier.verify_headers(&req.headers, port) {
            write_json_response(
                &mut stream,
                deny.http_status(),
                json!({"error": deny.message()}).to_string(),
            );
            return;
        }
    }
    let path = req.path.clone();
    let query = req.query.clone();

    // 유일한 쓰기 경로: <repo>/.herdr/todo-path 한 줄 파일 쓰기/삭제.
    if req.method == "POST" && path == "/api/tasks/location" {
        if !is_local_json_write(&req, port) {
            write_json_response(&mut stream, "403 Forbidden", json!({"error": "local JSON request required"}).to_string());
            return;
        }
        let Some(body) = read_body(&mut reader, &req, MAX_TODO_LOCATION_BODY) else {
            write_json_response(&mut stream, "400 Bad Request", json!({"error": "body required"}).to_string());
            return;
        };
        let parsed: Result<Value, _> = serde_json::from_str(&body);
        let fields: Option<(String, String)> = parsed.ok().and_then(|v| {
            Some((
                v.get("repo")?.as_str()?.to_string(),
                v.get("todo").and_then(|t| t.as_str()).unwrap_or("").to_string(),
            ))
        });
        let (status, body) = match fields {
            Some((raw_repo, todo)) => match validate_tasks_repo(&raw_repo) {
                Ok(root) => {
                    let todo = todo.trim().to_string();
                    let file = root.join(TODO_PATH_FILE);
                    let outcome = if todo.is_empty() {
                        std::fs::remove_file(&file).or_else(|e| if e.kind() == std::io::ErrorKind::NotFound { Ok(()) } else { Err(e) })
                            .map_err(|e| e.to_string())
                            .and(Ok(None))
                    } else {
                        validate_task_location_spec(&todo)
                            .map_err(|e| e.to_string())
                            .and_then(|_| std::fs::create_dir_all(root.join(".herdr")).map_err(|e| e.to_string()))
                            .and_then(|_| std::fs::write(&file, format!("{todo}\n")).map_err(|e| e.to_string()))
                            .map(|_| Some(todo))
                    };
                    match outcome {
                        Ok(spec) => {
                            let tasks = match &spec {
                                Some(s) => match read_task_progress_at(&root, s) {
                                    Ok(tp) => tasks_json_of(tp.as_ref()),
                                    Err(_) => Value::Null,
                                },
                                None => collect_tasks_json(&root),
                            };
                            ("200 OK", json!({"repo": root, "todo_location": spec, "tasks": tasks}).to_string())
                        }
                        Err(msg) => ("500 Internal Server Error", json!({"error": msg}).to_string()),
                    }
                }
                Err(msg) => ("400 Bad Request", json!({"error": msg}).to_string()),
            },
            None => ("400 Bad Request", json!({"error": "repo and todo fields required"}).to_string()),
        };
        write_json_response(&mut stream, status, body);
        return;
    }
    if req.method == "POST" && path == "/api/lead/send" {
        handle_lead_send(&mut stream, &mut reader, &req, port, &shared_json);
        return;
    }
    if req.method == "POST" && path == "/api/footprint/scan" {
        // 발자국 즉시 재스캔 — 스캔은 읽기 전용이라 로컬/공개 오리진 쓰기 검증만 한다. 응답은 "요청 접수"이고
        // 결과는 클라이언트가 `/api/footprint`의 `at`이 바뀔 때까지 다시 읽는다.
        if !is_local_write(&req, port) {
            write_json_response(&mut stream, "403 Forbidden", json!({"error": "local request required"}).to_string());
            return;
        }
        let requested = scan_kick.0.lock().map(|mut g| { *g = true; true }).unwrap_or(false);
        scan_kick.1.notify_all();
        write_json_response(&mut stream, "200 OK", json!({"requested": requested}).to_string());
        return;
    }
    if req.method == "POST" && path == "/api/lead/attach" {
        handle_lead_attach(&mut stream, &mut reader, &req, port, &shared_json);
        return;
    }
    if req.method == "POST" && path == "/api/wake/toggle" {
        handle_wake_toggle(&mut stream, &mut reader, &req, port, &wake_mgr, &activity);
        return;
    }
    if req.method == "POST" && path == "/api/wake/now" {
        handle_wake_now(&mut stream, &mut reader, &req, port, &shared_json, &wake_mgr, &activity);
        return;
    }
    if req.method == "POST" && path == "/api/decision-api/config" {
        let env = adapter::process_env_map();
        let cfg_path = adapter::decision_api_config_path(&env);
        let secrets_path = adapter::decision_api_secrets_path(&env);
        handle_decision_api_config_post(&mut stream, &mut reader, &req, port, &activity, &cfg_path, &secrets_path);
        return;
    }
    if req.method == "POST" {
        write_json_response(&mut stream, "404 Not Found", json!({"error": "unknown POST endpoint"}).to_string());
        return;
    }

    if req.method == "GET" && path == "/api/decision-api/config" {
        let env = adapter::process_env_map();
        let cfg_path = adapter::decision_api_config_path(&env);
        let secrets_path = adapter::decision_api_secrets_path(&env);
        handle_decision_api_config_get(&mut stream, &cfg_path, &secrets_path);
        return;
    }
    if req.method == "GET" && path == "/api/lead/screen" {
        handle_lead_screen(&mut stream, &req, &shared_json);
        return;
    }
    if req.method == "GET" && path == "/api/notify" {
        handle_notify_inbox(&mut stream);
        return;
    }

    match path.as_str() {
        "/" | "/index.html" => {
            let body = WEB_HTML.as_bytes();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nCache-Control: no-cache\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes());
            let _ = stream.write_all(body);
        }
        "/api/snapshot" => {
            let body = shared_json
                .lock()
                .map(|g| g.clone())
                .unwrap_or_else(|_| "{}".to_string());
            write_json_response(&mut stream, "200 OK", body);
        }
        "/api/footprint" => {
            let snap = footprint_full.lock().ok().and_then(|g| g.clone());
            let body = match snap {
                Some(s) => serde_json::to_string(&s).unwrap_or_else(|_| "{}".to_string()),
                None => json!({ "error": "footprint scan not ready" }).to_string(),
            };
            write_json_response(&mut stream, "200 OK", body);
        }
        "/api/tasks" => {
            // 고정 저장소 하나의 할 일 — 캐시 없이 요청 시 읽기(클라이언트가 5초 간격으로 다시 부른다).
            // `todo`이 있으면 사용자가 지정한 위치(루트 기준 상대경로·폴더·글롭)에서 읽는다.
            let (status, body) = match query_param(query.as_deref(), "repo") {
                Some(raw) => match validate_tasks_repo(&raw) {
                    Ok(root) => {
                        let todo = query_param(query.as_deref(), "todo").filter(|t| !t.trim().is_empty())
                            .or_else(|| read_todo_location_file(&root));
                        let tasks = match todo.as_deref() {
                            Some(spec) => match read_task_progress_at(&root, spec) {
                                Ok(tp) => tasks_json_of(tp.as_ref()),
                                Err(msg) => {
                                    write_json_response(&mut stream, "400 Bad Request", json!({"error": msg}).to_string());
                                    return;
                                }
                            },
                            None => collect_tasks_json(&root),
                        };
                        ("200 OK", json!({"repo": root, "name": repo_display_name(&root), "todo_location": todo, "tasks": tasks}).to_string())
                    }
                    Err(msg) => ("400 Bad Request", json!({"error": msg}).to_string()),
                },
                None => ("400 Bad Request", json!({"error": "repo query param required"}).to_string()),
            };
            write_json_response(&mut stream, status, body);
        }
        "/api/stream" => {
            let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream; charset=utf-8\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\n\r\n";
            if stream.write_all(header.as_bytes()).is_err() {
                return;
            }
            activity.sse_clients.fetch_add(1, Ordering::Relaxed);
            activity.touch_http();
            let _guard = SseClientGuard(Arc::clone(&activity));
            let _ = stream.set_read_timeout(None);
            loop {
                let payload = shared_json
                    .lock()
                    .map(|g| g.clone())
                    .unwrap_or_else(|_| "{}".to_string());
                let frame = format!("event: snapshot\ndata: {payload}\n\n");
                if stream.write_all(frame.as_bytes()).is_err() || stream.flush().is_err() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(poll_ms));
            }
        }
        _ => {
            let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\nConnection: close\r\n\r\nNot Found");
        }
    }
}

pub fn cmd_serve(args: &ParsedArgs, _json: bool) -> CmdResult {
    let port: u16 = match optional_flag(args, "port") {
        None => 4747,
        Some(raw) => raw.trim().parse::<u16>().map_err(|_| {
            DgError::Usage(crate::args::UsageError(format!(
                "invalid --port \"{raw}\" (expected 1..65535)"
            )))
        })?,
    };
    let poll_ms: u64 = match optional_flag(args, "poll-ms") {
        None => 1500,
        Some(raw) => raw.trim().parse::<u64>().map_err(|_| {
            DgError::Usage(crate::args::UsageError(format!(
                "invalid --poll-ms \"{raw}\" (expected integer ms)"
            )))
        })?,
    }
    .clamp(500, 10_000);
    // 범위 탭(저장소 탭) 상한. 0은 무제한.
    let scope_tab_max: usize = match optional_flag(args, "scope-tabs") {
        None => 4,
        Some(raw) => raw.trim().parse::<usize>().map_err(|_| {
            DgError::Usage(crate::args::UsageError(format!(
                "invalid --scope-tabs \"{raw}\" (expected non-negative integer, 0 = unlimited)"
            )))
        })?,
    };

    let repo_filter = optional_flag(args, "repo").map(PathBuf::from);
    let repo_dir = repo_filter
        .clone()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")));
    // 외부 공개 오리진(쉼표 구분). Cloudflare Tunnel 뒤에서 쓰기(리드 전송·첨부·할 일 편집)를 허용하려면 필수.
    let public_origins = set_public_origins(optional_flag(args, "public-origin").as_deref());
    if !public_origins.is_empty() {
        println!("[dg serve] public origins allowed for writes: {}", public_origins.join(", "));
    }
    // Cloudflare Access 이중 인증 방어선(선택) — CLI 플래그가 환경변수보다 우선.
    let cf_team = optional_flag(args, "cf-access-team")
        .or_else(|| std::env::var("DGATE_CF_ACCESS_TEAM").ok());
    let cf_aud = optional_flag(args, "cf-access-aud")
        .or_else(|| std::env::var("DGATE_CF_ACCESS_AUD").ok());
    let cf_email = optional_flag(args, "cf-access-email")
        .or_else(|| std::env::var("DGATE_CF_ACCESS_EMAIL").ok());
    let cf_access: Option<Arc<CfAccessVerifier>> =
        match CfAccessConfig::from_inputs(cf_team.as_deref(), cf_aud.as_deref(), cf_email.as_deref()) {
            Ok(Some(cfg)) => {
                let verifier = Arc::new(CfAccessVerifier::new(cfg));
                let emails_desc = if verifier.config().allowed_emails.is_empty() {
                    "any-policy-email".to_string()
                } else {
                    verifier.config().allowed_emails.join(",")
                };
                match verifier.warm_up() {
                    Ok(n) => println!(
                        "[dg serve] Cloudflare Access JWT guard active (issuer={}, aud={}, emails={}, jwks={} keys)",
                        verifier.config().issuer,
                        verifier.config().audiences.join(","),
                        emails_desc,
                        n
                    ),
                    Err(e) => eprintln!(
                        "[dg serve] warning: Cloudflare Access JWT guard active (fail-closed) but initial JWKS fetch failed: {e}"
                    ),
                }
                Some(verifier)
            }
            Ok(None) => {
                if !public_origins.is_empty() {
                    eprintln!(
                        "[dg serve] warning: --public-origin active without --cf-access-team/--cf-access-aud; relying solely on front proxy auth"
                    );
                }
                None
            }
            Err(msg) => return Err(DgError::Usage(crate::args::UsageError(msg))),
        };
    let db_path = db_flag(args);

    let addr = format!("127.0.0.1:{port}");
    // 리스너를 열기 전에 먼저 — 한도가 낮으면 수락한 연결조차 복제하지 못해 405가 된다.
    let (fd_before, fd_after) = raise_nofile_limit();
    let fd_soft_limit = current_nofile_soft();
    if fd_after > fd_before {
        println!("[dg serve] open-file limit raised: soft {fd_before} → {fd_after} (SSE·요청 연결이 오래 살아도 405로 끊기지 않도록)");
    }
    let listener = TcpListener::bind(&addr)
        .map_err(|e| DgError::Fatal(format!("localhost {addr} 바인드 실패: {e}")))?;

    let mut opts = LiveSyncOptions::new(repo_dir.clone());
    opts.repo_filter_dir = repo_filter.clone();
    let mut snapshotter = LiveSyncSnapshotter::new(opts);
    let mut system_cache = SystemTelemetryCache::new();
    let mut local_repo_cache = LocalRepoCache::new();
    let mut task_repo_cache = TaskRepoCache::default();
    // 발자국: 첫 스냅숏은 저장된 latest.json으로 즉시 채우고(없으면 null), 새 스캔은 10초 뒤 스레드에서.
    let mut footprint = FootprintState::default();
    if let Ok(mut guard) = footprint.scanned.lock() {
        *guard = load_latest();
    }
    let scan_kick: ScanKick = Arc::new((Mutex::new(false), std::sync::Condvar::new()));
    FootprintState::run_scan_loop(footprint.scanned.clone(), Arc::clone(&scan_kick));
    // HTTP 핸들러가 읽는 전체 JSON(감사 포함) — 폴러 스레드가 footprint 상태를 가져가므로 Arc를 먼저 복제한다.
    let footprint_full = Arc::clone(&footprint.audited);

    let auto_wake_default = bool_flag(args, "auto-wake");
    let auto_wake_idle_secs: u64 = match optional_flag(args, "auto-wake-idle-secs") {
        None => DEFAULT_IDLE_GRACE_SECS,
        Some(raw) => raw.trim().parse::<u64>().map_err(|_| {
            DgError::Usage(crate::args::UsageError(format!(
                "invalid --auto-wake-idle-secs \"{raw}\" (expected integer secs)"
            )))
        })?,
    }
    .clamp(10, 3600);
    let auto_wake_solo_secs: u64 = match optional_flag(args, "auto-wake-solo-secs") {
        None => DEFAULT_SOLO_GRACE_SECS,
        Some(raw) => raw.trim().parse::<u64>().map_err(|_| {
            DgError::Usage(crate::args::UsageError(format!(
                "invalid --auto-wake-solo-secs \"{raw}\" (expected integer secs)"
            )))
        })?,
    }
    .clamp(10, 3600);
    let auto_wake_cooldown_secs: u64 = match optional_flag(args, "auto-wake-cooldown-secs") {
        None => DEFAULT_COOLDOWN_SECS,
        Some(raw) => raw.trim().parse::<u64>().map_err(|_| {
            DgError::Usage(crate::args::UsageError(format!(
                "invalid --auto-wake-cooldown-secs \"{raw}\" (expected integer secs)"
            )))
        })?,
    }
    .clamp(30, 86_400);
    let auto_wake_max: u32 = match optional_flag(args, "auto-wake-max") {
        None => DEFAULT_MAX_CONSECUTIVE,
        Some(raw) => raw.trim().parse::<u32>().map_err(|_| {
            DgError::Usage(crate::args::UsageError(format!(
                "invalid --auto-wake-max \"{raw}\" (expected integer 1..20)"
            )))
        })?,
    }
    .clamp(1, 20);
    let wake_state_path = optional_flag(args, "auto-wake-state")
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var("DGATE_WAKE_STATE_FILE")
                .ok()
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .map(PathBuf::from)
        })
        .unwrap_or_else(default_wake_state_path);
    let wake_mgr = Arc::new(WakeManager::with_state_path(
        WakeConfig {
            default_enabled: auto_wake_default,
            idle_grace_secs: auto_wake_idle_secs,
            solo_grace_secs: auto_wake_solo_secs,
            cooldown_secs: auto_wake_cooldown_secs,
            max_consecutive: auto_wake_max,
        },
        wake_state_path.clone(),
    ));
    let (restored_on, restored_off) = wake_mgr.persisted_toggle_counts();
    if restored_on + restored_off > 0 {
        println!(
            "[dg serve] restored auto-wake toggles from {} ({} enabled, {} disabled)",
            dgate_core::footprint::abbreviate_home(&wake_state_path.to_string_lossy()),
            restored_on,
            restored_off
        );
    }
    if auto_wake_default {
        println!(
            "[dg serve] auto-wake enabled by default (idle grace {}s, solo grace {}s, cooldown {}s, max {})",
            auto_wake_idle_secs, auto_wake_solo_secs, auto_wake_cooldown_secs, auto_wake_max
        );
    }

    let mut ro_db: Option<rusqlite::Connection> = None;
    let (initial, _initial_due) = build_web_snapshot(
        db_path.as_deref(),
        &mut ro_db,
        repo_filter.as_ref(),
        &mut snapshotter,
        &repo_dir,
        &mut local_repo_cache,
        &mut task_repo_cache,
        &mut system_cache,
        &mut footprint,
        &wake_mgr,
        scope_tab_max,
    );
    let shared_json = Arc::new(Mutex::new(
        serde_json::to_string(&initial).unwrap_or_else(|_| "{}".to_string()),
    ));
    let activity = Arc::new(PollActivity::new());

    // 백그라운드 폴러 스레드 — N개의 SSE 클라이언트가 붙어도 ps/hc 스캔은 1회만 수행.
    // 연결 클라이언트 0개 + 30초 유휴 시 15초 백오프, HTTP/SSE 접속 즉시 기상.
    let bg_json = Arc::clone(&shared_json);
    let bg_db = db_path.clone();
    let bg_repo = repo_filter.clone();
    let bg_repo_dir = repo_dir.clone();
    let bg_activity = Arc::clone(&activity);
    let bg_wake = Arc::clone(&wake_mgr);
    let mut fd_warned = false;
    std::thread::spawn(move || loop {
        bg_activity.wait_next(poll_ms);
        let (snap, due_wakes) = build_web_snapshot(
            bg_db.as_deref(),
            &mut ro_db,
            bg_repo.as_ref(),
            &mut snapshotter,
            &bg_repo_dir,
            &mut local_repo_cache,
            &mut task_repo_cache,
            &mut system_cache,
            &mut footprint,
            &bg_wake,
            scope_tab_max,
        );
        if let Ok(text) = serde_json::to_string(&snap) {
            if let Ok(mut guard) = bg_json.lock() {
                *guard = text;
            }
        }
        for pending in due_wakes {
            dispatch_wake_async(Arc::clone(&bg_wake), pending, Arc::clone(&bg_activity));
        }
        // 열린 파일이 한도에 근접하면 경고 한 번 — 한도에 닿으면 새 연결이 전부 405(소켓 복제 실패)다.
        if let (Some(open), Some(soft)) = (open_fd_count(), fd_soft_limit) {
            if fd_pressure(open, soft) {
                if !fd_warned {
                    fd_warned = true;
                    eprintln!("[dg serve] warning: open files {open}/{soft} (≥70%) — at the limit every new connection fails with 405; look for leaked sockets/pipes");
                }
            } else {
                fd_warned = false;
            }
        }
    });

    println!("[dg serve] live SSE dashboard → http://{addr} (poll {poll_ms}ms, scope tabs {})", if scope_tab_max == 0 { "unlimited".to_string() } else { scope_tab_max.to_string() });
    for incoming in listener.incoming().flatten() {
        let s = Arc::clone(&shared_json);
        let fp = Arc::clone(&footprint_full);
        let kick = Arc::clone(&scan_kick);
        let act = Arc::clone(&activity);
        let cf = cf_access.clone();
        let wm = Arc::clone(&wake_mgr);
        std::thread::spawn(move || handle_client(incoming, s, fp, kick, act, cf, wm, poll_ms, port));
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Windows `canonicalize()`는 `\\?\` 접두(verbatim)를 붙인다 — 비교용으로만 뗀다.
    fn strip_verbatim(p: &std::path::Path) -> std::path::PathBuf {
        let s = p.to_string_lossy();
        match s.strip_prefix(r"\\?\") {
            Some(rest) => std::path::PathBuf::from(rest),
            None => p.to_path_buf(),
        }
    }

    #[test]
    fn parse_pid_extracts_numeric_wrap_pid() {
        assert_eq!(parse_pid_from_address("pid:35307"), Some(35307));
        assert_eq!(parse_pid_from_address("t3m1"), None);
        assert_eq!(parse_pid_from_address("herdr:seat-01"), None);
    }

    #[test]
    fn embedded_web_html_contains_footprint_panel_contract() {
        assert!(WEB_HTML.contains("/api/footprint"));
        assert!(WEB_HTML.contains("발자국 · 범위"));
        assert!(WEB_HTML.contains("data-fp-toggle"));
        assert!(WEB_HTML.contains("data-fp-refresh"));
    }

    #[test]
    fn embedded_web_html_contains_sse_endpoint() {
        assert!(WEB_HTML.contains("/api/stream"));
        assert!(WEB_HTML.contains("/api/snapshot"));
        assert!(WEB_HTML.contains("/api/decision-api/config"));
        assert!(WEB_HTML.contains("EventSource"));
    }

    #[test]
    fn embedded_web_html_contains_reference_grade_topology_contract() {
        for needle in [
            "#090c12",
            "min-height: calc(100vh - 96px)",
            "grid-template-columns: repeat(4, minmax(0, 1fr));",
            "dg hook --guard",
            "dg wrap watchdog",
            "dg checkpoint",
            "dg backprop",
            "herdr agent",
            "단일 리드",
            "읽기 전용",
            "하위 에이전트 · OS 프로세스 (ps / hc / herdr)",
            "Decision → Worker → Verify → Merge",
            "라우팅 상세",
            "감사 로그",
            "구성 요소 탐색",
            "판단 펄스",
            "animateMotion",
        ] {
            assert!(
                WEB_HTML.contains(needle),
                "missing dashboard contract: {needle}"
            );
        }
    }

    #[test]
    fn embedded_web_html_contains_local_factory_contract() {
        for needle in [
            "LOCAL TRIGGERS",
            "DGATE / LIVE RUNTIME",
            "LOCAL RESULTS",
            "Dispatch",
            "Brief Gate",
            "Rework / Esc",
            "OS / Herdr",
            "Worktree Commit",
            "Verdict PASS",
            "Checkpoint / Merge",
            "DB Telemetry",
            "로컬 상태",
            "로컬 흐름 시뮬레이션",
            "로컬 파이프라인",
            "최근 로컬 커밋",
            "Connector routing shape",
        ] {
            assert!(
                WEB_HTML.contains(needle),
                "missing local factory contract: {needle}"
            );
        }
        assert!(!WEB_HTML.to_lowercase().contains(concat!("git", "hub")));
    }

    #[test]
    fn parse_df_k_output_reads_root_disk_usage() {
        let fixture = "Filesystem   1024-blocks      Used  Available Capacity iused ifree %iused  Mounted on\n/dev/disk3s1    971563008 245760000 725803000    26%  1000  2000     1%   /\n";
        let usage = parse_df_k_output(fixture).expect("df fixture should parse");
        assert_eq!(usage.total_kb, 971_563_008);
        assert_eq!(usage.used_kb, 245_760_000);
        assert_eq!(usage.free_kb, 725_803_000);
        assert_eq!(usage.pct, 26.0);
    }

    #[test]
    fn parse_git_worktree_count_reads_porcelain_entries() {
        let fixture = "worktree /tmp/repo\nHEAD abc123\nbranch refs/heads/main\n\nworktree /tmp/repo-wt\nHEAD def456\nbranch refs/heads/feat/x\n";
        assert_eq!(parse_git_worktree_count(fixture), 2);
        assert_eq!(parse_git_worktree_count("branch refs/heads/main\n"), 0);
    }

    #[test]
    fn parse_recent_commits_output_reads_hash_subject_and_relative_time() {
        let fixture = "abc1234\u{1f}implement local repo card\u{1f}2 hours ago\ndef5678\u{1f}fix pipeline parser\u{1f}3 days ago\n";
        let commits = parse_recent_commits_output(fixture);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0]["hash"], "abc1234");
        assert_eq!(commits[0]["subject"], "implement local repo card");
        assert_eq!(commits[0]["rel_time"], "2 hours ago");
    }

    #[test]
    fn pipeline_summary_parser_reads_local_state_files() {
        let dir = tempfile::tempdir().expect("temp pipeline dir");
        std::fs::write(
            dir.path().join("run-a.json"),
            r#"{"schema_version":1,"run_id":"run-a","fork_id":"fk_a","brief_path":"brief.md","branch":"feat/a","phase":"coder_running","attempt":1,"max_reworks":2,"coder_model":"m1","verifier_model":"m2","history":[]}"#,
        )
        .expect("write running pipeline");
        std::fs::write(
            dir.path().join("run-b.json"),
            r#"{"schema_version":1,"run_id":"run-b","fork_id":"fk_b","brief_path":"brief.md","branch":"feat/b","phase":"ready_pr","attempt":0,"max_reworks":2,"coder_model":"m1","verifier_model":"m2","history":[]}"#,
        )
        .expect("write ready pipeline");
        std::fs::write(dir.path().join("ignored.txt"), "{}").expect("write non-json");

        let summaries = collect_pipeline_summaries(dir.path());
        assert_eq!(summaries.len(), 2);
        assert!(summaries.iter().any(|item| item.run_id == "run-a"
            && item.phase == "coder_running"
            && item.branch == "feat/a"
            && item.attempt == 1));
        let aggregate = collect_pipelines_json(dir.path());
        assert_eq!(aggregate["total"], 2);
        assert_eq!(aggregate["running"], 1);
        assert_eq!(aggregate["ready_pr"], 1);
        assert_eq!(aggregate["escalated"], 0);
        assert_eq!(aggregate["recent"].as_array().map(Vec::len), Some(2));
    }

    #[test]
    fn embedded_web_html_contains_tasks_pane_contract() {
        for needle in [
            "id=\"todoPane\"",
            "id=\"todoToggle\"",
            "id=\"taskCount\"",
            "function renderTodoPane()",
            "function visibleTaskBlocks(snap)",
            "/api/tasks?repo=",
            "dgate.tasks.pinned",
            "dgate.tasks.pane",
            "data-task-act=\"loc-open\"",
            "/api/tasks/location",
            "id=\"todoResizer\"",
            "id=\"inspResizer\"",
            "/api/tasks/location",
            ".herdr/todo-path",
            "id=\"todoResizer\"",
            "id=\"inspResizer\"",
            "task_repos_seen",
            "data-task-act=\"unpin\"",
            "body.replaceChildren(card)",
            "todo-wt-dock",
            "repeat(4, minmax(0, 1fr))",
            "/api/wake/toggle",
            "/api/wake/now",
            "data-task-act=\"wake-toggle\"",
            "data-task-act=\"wake-now\"",
            "id=\"todoToolbar\"",
            "id=\"todoSort\"",
            "data-filter=\"all\"",
            "data-filter=\"open\"",
            "data-filter=\"done\"",
            "dgate.tasks.filter",
            "dgate.tasks.sort",
            "function sortTaskItems(",
        ] {
            assert!(WEB_HTML.contains(needle), "HTML 계약 누락: {needle}");
        }
    }

    #[test]
    fn tasks_json_of_preserves_sorted_order_with_original_file_idx() {
        use dgate_core::task_progress::{TaskItem, TaskProgress};
        let tp = TaskProgress {
            source_name: "TODO.md".to_string(),
            done: 1,
            total: 3,
            pct: 33,
            items: vec![
                TaskItem { text: "P1-2 later priority".to_string(), done: false },
                TaskItem { text: "plain note".to_string(), done: true },
                TaskItem { text: "P0-1 urgent".to_string(), done: false },
            ],
        };
        let v = tasks_json_of(Some(&tp));
        let items = v["items"].as_array().expect("items array");
        assert_eq!(items.len(), 3);
        // 기본 정렬은 ID·등급순(P0-1 → P1-2 → plain)이며 각 항목은 원본 파일 순서 idx를 유지한다.
        assert_eq!(items[0]["text"], "P0-1 urgent");
        assert_eq!(items[0]["idx"], 2);
        assert_eq!(items[1]["text"], "P1-2 later priority");
        assert_eq!(items[1]["idx"], 0);
        assert_eq!(items[2]["text"], "plain note");
        assert_eq!(items[2]["idx"], 1);
        assert_eq!(items[2]["done"], true);
    }

    #[test]
    fn tasks_json_reports_omitted_items_when_list_is_capped() {
        use dgate_core::task_progress::{TaskItem, TaskProgress};
        // 개수(done/total)는 전체를 세지만 목록은 상한(MAX_ITEMS)에서 잘린다 — 빠진 개수를 노출해
        // 대시보드가 미완료 항목이 목록에 없다고 오판하지 않게 한다.
        let capped = TaskProgress {
            source_name: "TODO.md".to_string(),
            done: 5,
            total: 8,
            pct: 62,
            items: vec![TaskItem { text: "a".to_string(), done: true }; 4],
        };
        let v = tasks_json_of(Some(&capped));
        assert_eq!(v["total"], 8);
        assert_eq!(v["items"].as_array().unwrap().len(), 4);
        assert_eq!(v["omitted"], 4);

        let full = TaskProgress {
            source_name: "TODO.md".to_string(),
            done: 1,
            total: 2,
            pct: 50,
            items: vec![
                TaskItem { text: "a".to_string(), done: true },
                TaskItem { text: "b".to_string(), done: false },
            ],
        };
        assert_eq!(tasks_json_of(Some(&full))["omitted"], 0);
    }

    #[test]
    fn nofile_soft_target_respects_hard_cap_and_current() {
        // launchd 기본 256 → 목표 65,536, 경계 한도가 더 낮으면 그 값, 이미 충분하면 유지(None).
        assert_eq!(desired_nofile_soft(256, None), Some(NOFILE_TARGET));
        assert_eq!(desired_nofile_soft(256, Some(10_240)), Some(10_240));
        assert_eq!(desired_nofile_soft(256, Some(256)), None);
        assert_eq!(desired_nofile_soft(NOFILE_TARGET + 1, None), None);
    }

    #[test]
    fn fd_pressure_triggers_at_70_percent() {
        assert!(!fd_pressure(179, 256));
        assert!(fd_pressure(180, 256));
        assert!(fd_pressure(256, 256));
        assert!(!fd_pressure(14, 65_536));
    }

    #[test]
    fn request_read_failure_names_reason_without_header_values() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let mut client = TcpStream::connect(listener.local_addr().unwrap()).expect("connect");
        let (mut server_stream, _) = listener.accept().expect("accept");
        client
            .write_all(b"OPTIONS /api/x HTTP/1.1\r\nHost: a\r\nCookie: SECRET=1\r\nX-Ok: v\r\n\r\n")
            .expect("write req");
        let fail = read_request_target_diag(&mut server_stream).err().expect("unsupported method must fail");
        assert!(fail.reason.contains("unsupported method OPTIONS"), "{}", fail.reason);
        let line = fail.log_line(Some("127.0.0.1:5555".to_string()), 12);
        assert!(line.starts_with("[dg serve] 405 request-read failed:"), "{line}");
        assert!(line.contains("peer=127.0.0.1:5555") && line.contains("elapsed_ms=12"), "{line}");
        // 진단 로그는 헤더 이름까지만 남기고 값(JWT·쿠키)은 절대 쓰지 않는다.
        assert!(!line.contains("SECRET=1"), "{line}");
    }

    #[test]
    fn request_read_failure_reports_eof_before_request_line() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let client = TcpStream::connect(listener.local_addr().unwrap()).expect("connect");
        let (mut server_stream, _) = listener.accept().expect("accept");
        client.shutdown(std::net::Shutdown::Write).expect("half-close");
        let fail = read_request_target_diag(&mut server_stream).err().expect("eof must fail");
        assert!(fail.reason.contains("eof before request line"), "{}", fail.reason);
    }

    #[test]
    fn repo_scope_tab_opens_stage_instead_of_chat() {
        // 상단 프로젝트(범위) 탭 클릭 처리기: 모바일 레이아웃에서 기본 열림은 채팅이 아니라 흐름이어야 한다.
        let at = WEB_HTML
            .find("repoFilter = el.getAttribute('data-repo');")
            .expect("repo tab click handler");
        let handler = &WEB_HTML[at..at + 900];
        assert!(handler.contains("setMobileTab('stage')"), "프로젝트 탭 클릭 시 흐름 탭으로 열어야 한다");
        assert!(!handler.contains("setMobileTab('chat')"), "프로젝트 탭 클릭이 채팅 탭을 강제하면 안 된다");
    }

    #[test]
    fn embedded_web_html_contains_mobile_compact_chat_contract() {
        for needle in [
            "body.mtab-chat .topchrome",
            "body.mtab-chat.mob-kb .app",
            "data-lc-act=\"quick-toggle\"",
            "data-lc-act=\"meta-toggle\"",
            "lc-quick-open",
            "lc-meta-open",
            "function autoSizeLeadTextarea()",
            "dgate.lead.mobQuick",
            "dgate.lead.mobMeta",
            "--mob-vvh",
            "data-task-omitted",
        ] {
            assert!(
                WEB_HTML.contains(needle),
                "모바일 채팅 컴팩트 레이아웃 계약 누락: {needle}"
            );
        }
    }

    #[test]
    fn tasks_json_lists_items_with_done_flags() {
        let dir = tempfile::tempdir().expect("temp tasks repo");
        std::fs::write(dir.path().join("TODO.md"), "- [x] 파서 확장\n- [ ] 웹 UI 표시\n- [ ] README 동기화\n").expect("write TODO.md");
        let tasks = collect_tasks_json(dir.path());
        assert_eq!(tasks["source_name"], "TODO.md");
        assert_eq!(tasks["done"], 1);
        assert_eq!(tasks["total"], 3);
        assert_eq!(tasks["pct"], 33);
        let items = tasks["items"].as_array().expect("items array");
        assert_eq!(items.len(), 3);
        assert_eq!(items[0], json!({"text": "파서 확장", "done": true, "idx": 0}));
        assert_eq!(items[1], json!({"text": "웹 UI 표시", "done": false, "idx": 1}));
        // 호출 뒤에도 저장소 파일은 그대로다(읽기전용).
        assert_eq!(std::fs::read_to_string(dir.path().join("TODO.md")).unwrap(), "- [x] 파서 확장\n- [ ] 웹 UI 표시\n- [ ] README 동기화\n");
    }

    #[test]
    fn tasks_json_is_null_without_checklist_file() {
        let dir = tempfile::tempdir().expect("temp empty repo");
        assert_eq!(collect_tasks_json(dir.path()), Value::Null);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    fn make_git_repo_with_todo(tag_dir: &str, todo: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().expect("temp git repo");
        let root = dir.path().join(tag_dir);
        std::fs::create_dir_all(root.join("sub")).expect("mkdir");
        let _ = run_command_capture(
            "git",
            &["-C", root.to_str().unwrap(), "init", "-q"],
            Duration::from_secs(5),
        );
        std::fs::write(root.join("TODO.md"), todo).expect("write TODO.md");
        (dir, root)
    }

    #[test]
    fn task_repo_cache_groups_workers_by_tag_and_keeps_seen() {
        let (_a, alpha) = make_git_repo_with_todo("alpha", "- [x] a1\n- [ ] a2\n");
        let (_b, beta) = make_git_repo_with_todo("beta", "- [ ] b1\n");
        let base = tempfile::tempdir().expect("temp base");
        let base_root = base.path().canonicalize().unwrap();
        let sub_cwd = alpha.join("sub");
        // alpha의 연결 워크트리(.git 파일이 alpha/.git/worktrees/fix-1을 가리킴) — 루트는 alpha로 환원.
        let wt = tempfile::tempdir().expect("temp worktree");
        let wt_cwd = wt.path().join("alpha-worktrees").join("fix-1");
        std::fs::create_dir_all(&wt_cwd).expect("mkdir worktree");
        std::fs::create_dir_all(alpha.join(".git").join("worktrees").join("fix-1")).expect("mkdir gitdir");
        std::fs::write(wt_cwd.join(".git"), format!("gitdir: {}\n", alpha.join(".git").join("worktrees").join("fix-1").display())).expect("write .git file");
        let mut cache = TaskRepoCache::default();

        // 같은 저장소의 워커 셋(sub 디렉터리·연결 워크트리 cwd 포함 → 한 루트) + 다른 저장소 하나. cwd 없는 워커는 무시.
        let (repos, seen) = cache.collect(
            vec![
                (sub_cwd.to_str(), "alpha"),
                (wt_cwd.to_str(), "alpha"),
                (beta.to_str(), "beta"),
                (None, "gamma"),
            ],
            &base_root,
            "base",
        );
        assert_eq!(repos.len(), 2, "{repos:?}");
        assert_eq!(repos[0]["repo"], "alpha");
        assert_eq!(PathBuf::from(repos[0]["path"].as_str().unwrap()), strip_verbatim(&alpha.canonicalize().unwrap()));
        assert_eq!(repos[0]["tasks"]["total"], 2);
        assert_eq!(repos[0]["tasks"]["done"], 1);
        assert_eq!(repos[1]["repo"], "beta");
        let seen_names: Vec<&str> = seen.iter().map(|s| s["repo"].as_str().unwrap()).collect();
        assert_eq!(seen_names, vec!["alpha", "base", "beta"]);

        // 기준 저장소와 같은 경로의 워커는 task_repos에서 빠지고 seen에만 남는다.
        let (repos, seen) = cache.collect(vec![(base_root.to_str(), "alpha")], &base_root, "base");
        assert!(repos.is_empty(), "{repos:?}");
        assert_eq!(seen.len(), 3);

        // 할 일 파일은 건드리지 않는다(읽기전용).
        assert_eq!(std::fs::read_to_string(beta.join("TODO.md")).unwrap(), "- [ ] b1\n");
    }

    #[test]
    fn validate_tasks_repo_accepts_only_git_directories() {
        let (_d, root) = make_git_repo_with_todo("gamma", "- [ ] g\n");
        let root = root.canonicalize().unwrap();
        assert_eq!(validate_tasks_repo(root.to_str().unwrap()), Ok(root.clone()));
        // git이 아는 일반 폴더도 저장소 블록으로 쓸 수 있다(할 일 폴더가 git 밖일 수 있다). 파일은 거부.
        let sub = root.join("sub");
        assert_eq!(validate_tasks_repo(sub.to_str().unwrap()), Ok(sub.canonicalize().unwrap()));
        assert_eq!(validate_tasks_repo("relative/path"), Err("repo must be an absolute path"));
        let nonexistent = std::env::temp_dir().join("dg-nonexistent-zzz-9f1");
        assert_eq!(validate_tasks_repo(nonexistent.to_str().unwrap()), Err("repo path not found"));
        let file = root.join("TODO.md");
        assert_eq!(validate_tasks_repo(file.to_str().unwrap()), Err("repo is not a directory"));
    }

    #[test]
    fn todo_location_file_drives_repo_tasks_and_invalid_specs_are_ignored() {
        let (_d, root) = make_git_repo_with_todo("epsilon", "- [ ] root\n");
        std::fs::create_dir_all(root.join("plans")).expect("mkdir");
        std::fs::write(root.join("plans").join("backlog-todo.md"), "- [x] a\n- [ ] b\n- [ ] c\n").expect("write");
        let canon = validate_tasks_repo(root.to_str().unwrap()).expect("valid repo");
        // 파일이 없으면 기본 탐색(루트 TODO.md), todo_location 없음.
        assert_eq!(read_todo_location_file(&canon), None);
        assert_eq!(read_repo_tasks(&canon)["source_name"], "TODO.md");
        // 파일이 있으면 그 위치로 읽는다.
        std::fs::create_dir_all(canon.join(".herdr")).expect("mkdir .herdr");
        std::fs::write(canon.join(TODO_PATH_FILE), "plans/*todo.md\n").expect("write todo-path");
        assert_eq!(read_todo_location_file(&canon).as_deref(), Some("plans/*todo.md"));
        let t = read_repo_tasks(&canon);
        assert_eq!((t["done"].as_u64(), t["total"].as_u64()), (Some(1), Some(3)));
        assert!(t["source_name"].as_str().unwrap().starts_with("plans/backlog-todo.md"));
        // 잘못된 규칙(..)은 무시하고 기본 탐색으로 돌아간다 — 죽지 않는다.
        std::fs::write(canon.join(TODO_PATH_FILE), "../x\n").expect("write bad");
        assert_eq!(read_todo_location_file(&canon), None);
        assert_eq!(read_repo_tasks(&canon)["source_name"], "TODO.md");
    }

    #[test]
    fn local_json_write_guard() {
        let mk = |ct: Option<&str>, host: Option<&str>, origin: Option<&str>| HttpRequest {
            method: "POST".into(),
            path: "/api/tasks/location".into(),
            query: None,
            headers: vec![
                ct.map(|v| ("Content-Type".to_string(), v.to_string())),
                host.map(|v| ("Host".to_string(), v.to_string())),
                origin.map(|v| ("Origin".to_string(), v.to_string())),
            ].into_iter().flatten().collect(),
        };
        assert!(is_local_json_write(&mk(Some("application/json"), Some("127.0.0.1:4747"), Some("http://127.0.0.1:4747")), 4747));
        assert!(is_local_json_write(&mk(Some("application/json"), Some("localhost:4747"), None), 4747));
        // 폼(크로스 사이트에서 보낼 수 있는 형태)·외부 오리진·다른 Host는 거부.
        assert!(!is_local_json_write(&mk(Some("application/x-www-form-urlencoded"), Some("127.0.0.1:4747"), None), 4747));
        assert!(!is_local_json_write(&mk(Some("application/json"), Some("127.0.0.1:4747"), Some("http://evil.example")), 4747));
        assert!(!is_local_json_write(&mk(Some("application/json"), Some("evil.example:4747"), None), 4747));
        assert!(!is_local_json_write(&mk(None, Some("127.0.0.1:4747"), None), 4747));
        // 공개 오리진이 지정돼 있으면 그 Host+Origin의 JSON 쓰기도 허용, 다른 Host는 여전히 거부.
        let _ = PUBLIC_ORIGINS.get_or_init(|| vec!["https://dg.example.com".to_string(), "https://x.example:8443".to_string()]);
        assert!(is_local_json_write(&mk(Some("application/json"), Some("dg.example.com"), Some("https://dg.example.com")), 4747));
        assert!(is_local_json_write(&mk(Some("application/json"), Some("x.example:8443"), Some("https://x.example:8443")), 4747));
        // 로컬 오리진은 종전대로 신뢰(같은 대시보드의 localhost 탭) — 공개 Host로도 허용.
        assert!(is_local_json_write(&mk(Some("application/json"), Some("dg.example.com"), Some("http://127.0.0.1:4747")), 4747));
        assert!(!is_local_json_write(&mk(Some("application/json"), Some("dg.example.com"), Some("https://evil.example")), 4747));
        assert!(!is_local_json_write(&mk(Some("application/json"), Some("evil.example"), Some("https://dg.example.com")), 4747));
        assert!(!is_local_json_write(&mk(Some("text/plain"), Some("dg.example.com"), Some("https://dg.example.com")), 4747));
        // Origin: null, 접두사 위장(127.0.0.1.evil.com), 중복 Host는 모두 거부.
        assert!(!is_local_json_write(&mk(Some("application/json"), Some("127.0.0.1:4747"), Some("null")), 4747));
        assert!(!is_local_json_write(&mk(Some("application/json"), Some("127.0.0.1:4747"), Some("http://127.0.0.1.evil.com")), 4747));
        let dup_host = HttpRequest {
            method: "POST".into(),
            path: "/api/tasks/location".into(),
            query: None,
            headers: vec![
                ("Content-Type".into(), "application/json".into()),
                ("Host".into(), "127.0.0.1:4747".into()),
                ("Host".into(), "evil.example".into()),
            ],
        };
        assert!(!is_local_json_write(&dup_host, 4747));
    }

    #[test]
    fn handle_client_enforces_cf_access_gate_for_external_and_allows_local() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let port = listener.local_addr().unwrap().port();
        let cfg = CfAccessConfig::from_inputs(
            Some("example-team"),
            Some("aud-tag-1234567890"),
            Some("owner@example.com"),
        )
        .unwrap()
        .unwrap();
        let verifier = Arc::new(CfAccessVerifier::with_fetcher(
            cfg,
            Arc::new(|_| Err("offline test".to_string())),
        ));
        let shared = Arc::new(Mutex::new(r#"{"ok":true}"#.to_string()));
        let fp: Arc<Mutex<Option<FootprintSnapshot>>> = Arc::new(Mutex::new(None));
        let kick: ScanKick = Arc::new((Mutex::new(false), Condvar::new()));
        let act = Arc::new(PollActivity::new());
        let wm = Arc::new(WakeManager::new(WakeConfig::default()));

        let send_raw = |raw_req: &str| -> String {
            let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
            let (server_stream, _) = listener.accept().expect("accept");
            client.write_all(raw_req.as_bytes()).expect("write req");
            handle_client(
                server_stream,
                Arc::clone(&shared),
                Arc::clone(&fp),
                Arc::clone(&kick),
                Arc::clone(&act),
                Some(Arc::clone(&verifier)),
                Arc::clone(&wm),
                1000,
                port,
            );
            let mut resp = String::new();
            client.read_to_string(&mut resp).expect("read resp");
            resp
        };

        // 1) 직접 로컬 루프백 GET /api/snapshot → 200 OK.
        let local_resp = send_raw(&format!(
            "GET /api/snapshot HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
        ));
        assert!(local_resp.starts_with("HTTP/1.1 200 OK\r\n"), "{local_resp}");
        assert!(local_resp.contains(r#"{"ok":true}"#));

        // 2) 외부 Host로 GET /api/snapshot (JWT 없음) → 401 Unauthorized, 스냅숏 본문 미노출.
        let ext_resp = send_raw("GET /api/snapshot HTTP/1.1\r\nHost: dg.example.com\r\n\r\n");
        assert!(ext_resp.starts_with("HTTP/1.1 401 Unauthorized\r\n"), "{ext_resp}");
        assert!(!ext_resp.contains(r#"{"ok":true}"#));

        // 2b) 외부 Host로 변조된 JWT 헤더를 붙여 POST /api/footprint/scan → 401 차단.
        let forged_resp = send_raw(
            "POST /api/footprint/scan HTTP/1.1\r\nHost: dg.example.com\r\nOrigin: https://dg.example.com\r\nCf-Access-Jwt-Assertion: bad.jwt.token\r\nContent-Length: 0\r\n\r\n",
        );
        assert!(forged_resp.starts_with("HTTP/1.1 401 Unauthorized\r\n"), "{forged_resp}");

        // 3) Host가 127.0.0.1이어도 Cf-Connecting-Ip 프록시 헤더가 있으면 401 차단.
        let proxied_resp = send_raw(&format!(
            "GET /api/snapshot HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nCf-Connecting-Ip: 203.0.113.5\r\n\r\n"
        ));
        assert!(proxied_resp.starts_with("HTTP/1.1 401 Unauthorized\r\n"), "{proxied_resp}");
    }

    #[test]
    fn decision_api_config_endpoints_guard_save_validate_and_reset() {
        let state_dir = tempfile::tempdir().expect("state tempdir");
        let cfg_path = state_dir.path().join("decision-api.json");
        let secrets_path = state_dir.path().join("secrets.env");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let port = listener.local_addr().unwrap().port();
        let act = Arc::new(PollActivity::new());

        let send_post = |host: &str, body: &str| -> String {
            let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
            let (mut server_stream, _) = listener.accept().expect("accept");
            let raw = format!(
                "POST /api/decision-api/config HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            client.write_all(raw.as_bytes()).expect("write req");
            let (req, mut reader) = read_request_target_diag(&mut server_stream).expect("parse req");
            handle_decision_api_config_post(
                &mut server_stream,
                &mut reader,
                &req,
                port,
                &act,
                &cfg_path,
                &secrets_path,
            );
            let _ = server_stream.shutdown(std::net::Shutdown::Both);
            drop(reader);
            drop(server_stream);
            let mut resp = String::new();
            client.read_to_string(&mut resp).expect("read resp");
            resp
        };

        // 1) 외부 Host 차단 → 403
        let blocked = send_post("evil.example", r#"{"mode":"shadow"}"#);
        assert!(blocked.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{blocked}");

        // 2) 정상 저장 + API 키 저장 → 200 OK, secrets.env 기록, 응답 본문에 키 원문 미노출
        let local = format!("127.0.0.1:{port}");
        let secret_p = "SECRET-PRIMARY-TEST-KEY-98765";
        let secret_f = "SECRET-FALLBACK-TEST-KEY-54321";
        let body = json!({
            "mode": "shadow",
            "model": "gemini-decision-2",
            "fallback_enabled": true,
            "fallback_model": "jev-latest",
            "timeout_ms": 2500,
            "primary_api_key": secret_p,
            "fallback_api_key": secret_f
        })
        .to_string();
        let ok = send_post(&local, &body);
        assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");
        assert!(ok.contains(r#""ok":true"#) && ok.contains(r#""mode":"shadow""#), "{ok}");
        assert!(!ok.contains(secret_p), "응답에 primary 키 원문 노출 금지");
        assert!(!ok.contains(secret_f), "응답에 fallback 키 원문 노출 금지");
        assert!(ok.contains(r#""primary_file":true"#) && ok.contains(r#""fallback_file":true"#), "{ok}");
        let loaded = adapter::load_decision_api_persisted_at(&cfg_path);
        assert_eq!(loaded.mode, Some(DecisionApiMode::Shadow));
        assert_eq!(loaded.model.as_deref(), Some("gemini-decision-2"));
        assert_eq!(loaded.fallback_enabled, Some(true));
        assert_eq!(loaded.fallback_model.as_deref(), Some("jev-latest"));
        assert_eq!(loaded.timeout_ms, Some(2500));
        let cfg_raw = std::fs::read_to_string(&cfg_path).unwrap();
        assert!(!cfg_raw.contains(secret_p) && !cfg_raw.contains(secret_f), "decision-api.json에 키 미저장");

        // 3) 잘못된 값 → 400 Bad Request
        let bad_mode = send_post(&local, r#"{"mode":"turbo"}"#);
        assert!(bad_mode.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{bad_mode}");
        let bad_timeout = send_post(&local, r#"{"timeout_ms":5}"#);
        assert!(bad_timeout.starts_with("HTTP/1.1 400 Bad Request\r\n"), "{bad_timeout}");

        // 4) 키 삭제 → secrets.env에서 제거
        let cleared = send_post(&local, r#"{"clear_primary_api_key":true}"#);
        assert!(cleared.starts_with("HTTP/1.1 200 OK\r\n"), "{cleared}");
        assert!(cleared.contains(r#""primary_file":false"#), "{cleared}");

        // 5) reset → 200 OK + config 파일 제거
        let reset = send_post(&local, r#"{"reset":true}"#);
        assert!(reset.starts_with("HTTP/1.1 200 OK\r\n"), "{reset}");
        assert!(!cfg_path.exists());
    }

    #[test]
    fn wake_endpoints_toggle_and_enforce_guards() {
        let (_d, root) = make_git_repo_with_todo("wake-repo", "- [ ] open task\n");
        let canon = root.canonicalize().unwrap();
        let state_dir = tempfile::tempdir().expect("state tempdir");
        let wake_state_file = state_dir.path().join("lead-wake.json");
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind ephemeral");
        let port = listener.local_addr().unwrap().port();
        let shared = Arc::new(Mutex::new(r#"{"leads":[]}"#.to_string()));
        let fp: Arc<Mutex<Option<FootprintSnapshot>>> = Arc::new(Mutex::new(None));
        let kick: ScanKick = Arc::new((Mutex::new(false), Condvar::new()));
        let act = Arc::new(PollActivity::new());
        let wm = Arc::new(WakeManager::with_state_path(
            WakeConfig::default(),
            wake_state_file.clone(),
        ));

        let send_post = |path: &str, host: &str, body: &str| -> String {
            let mut client = TcpStream::connect(("127.0.0.1", port)).expect("connect");
            let (server_stream, _) = listener.accept().expect("accept");
            let raw = format!(
                "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            client.write_all(raw.as_bytes()).expect("write req");
            handle_client(
                server_stream,
                Arc::clone(&shared),
                Arc::clone(&fp),
                Arc::clone(&kick),
                Arc::clone(&act),
                None,
                Arc::clone(&wm),
                1000,
                port,
            );
            let mut resp = String::new();
            client.read_to_string(&mut resp).expect("read resp");
            resp
        };

        // 1) 외부 Host는 403 차단
        let body = json!({"repo": canon.to_string_lossy(), "enabled": true}).to_string();
        let blocked = send_post("/api/wake/toggle", "evil.example", &body);
        assert!(blocked.starts_with("HTTP/1.1 403 Forbidden\r\n"), "{blocked}");

        // 2) 로컬 JSON POST /api/wake/toggle → 200 OK + enabled=true + 디스크 영속화
        let ok = send_post("/api/wake/toggle", &format!("127.0.0.1:{port}"), &body);
        assert!(ok.starts_with("HTTP/1.1 200 OK\r\n"), "{ok}");
        assert!(
            ok.contains(r#""ok":true"#)
                && ok.contains(r#""enabled":true"#)
                && ok.contains(r#""persisted":true"#),
            "{ok}"
        );
        // 새 WakeManager로 재시작 시 동일 저장소가 enabled=true로 복원되는지 확인
        let reloaded = WakeManager::with_state_path(WakeConfig::default(), wake_state_file);
        assert_eq!(reloaded.persisted_toggle_counts(), (1, 0));
        let (snap_after, _) = reloaded.evaluate(&[], 1_000);
        assert_eq!(snap_after["repos"][canon.to_string_lossy().as_ref()]["enabled"], true);

        // 3) 살아 있는 리드 없는 상태에서 /api/wake/now → no_lead 응답(새 세션 미기동)
        let now_body = json!({"repo": canon.to_string_lossy()}).to_string();
        let no_lead = send_post("/api/wake/now", &format!("127.0.0.1:{port}"), &now_body);
        assert!(no_lead.starts_with("HTTP/1.1 200 OK\r\n"), "{no_lead}");
        assert!(no_lead.contains(r#""code":"no_lead""#), "{no_lead}");
    }

    #[test]
    fn collect_wake_observations_counts_hc_children_without_double_counting() {
        use dgate_core::live_sync::{HcExecRunner, LiveSyncOptions};

        let (_d, root) = make_git_repo_with_todo("wake-hc-child", "- [ ] task 1\n- [ ] task 2\n");
        let canon = root.canonicalize().unwrap();
        let canon_str = canon.to_string_lossy().into_owned();

        struct MockHc(String);
        impl HcExecRunner for MockHc {
            fn exec(&self, bin: &str, args: &[&str], _timeout_ms: u64) -> Result<String, String> {
                if bin == "hc" && args.first().copied() == Some("ls") {
                    return Ok(self.0.clone());
                }
                Err("not mocked".to_string())
            }
        }
        // t10(리드) 산하에 live 자식 3개:
        // t11(terminal_address로 잡힌 코더), t12(bash 래퍼 자문 — OS 미노출), t13(sh 래퍼 — owner_address=t13, term=None)
        let ls_json = json!({
            "terminals": [
                {"address": "t10", "agent": "antigravity", "state": "live", "status": "working", "cwd": canon_str},
                {"address": "t11", "agent": "dg", "name": "coder-a", "parent": "t10", "state": "live", "cwd": canon_str},
                {"address": "t12", "agent": "bash", "name": "advisor-g1", "parent": "t10", "state": "live", "cwd": canon_str},
                {"address": "t13", "agent": "sh", "name": "coder-sh", "parent": "t10", "state": "live", "cwd": canon_str}
            ]
        })
        .to_string();
        let mut opts = LiveSyncOptions::new(canon.clone());
        opts.exec_runner = Arc::new(MockHc(ls_json));
        opts.proc_lister = Arc::new(|| Some(String::new()));
        let mut snapshotter = LiveSyncSnapshotter::new(opts);
        let _ = snapshotter.tick_now();

        let make_worker = |addr: &str,
                           owner: Option<&str>,
                           term: Option<&str>,
                           slot: LiveWorkerSlot,
                           name: &str,
                           cli: &str| LiveWorkerInfo {
            slot,
            badge: name.to_string(),
            short_model: cli.to_string(),
            model_name: cli.to_string(),
            address: addr.to_string(),
            owner_address: owner.map(str::to_string),
            terminal_address: term.map(str::to_string),
            name: name.to_string(),
            cwd: Some(canon_str.clone()),
            repo_tag: "wake-hc-child".to_string(),
            activity: String::new(),
            status: Some("working".to_string()),
            turn: None,
            cli: cli.to_string(),
            model: None,
            effort: None,
            subagent_warning: None,
            recent_io: Vec::new(),
            recent_output: Vec::new(),
        };
        let lead = make_worker("t10", None, None, LiveWorkerSlot::Lead, "lead", "agy");
        let os_coder = make_worker(
            "pid:99999",
            Some("t10"),
            Some("t11"),
            LiveWorkerSlot::Coder,
            "coder-a",
            "devin",
        );
        let sh_coder = make_worker(
            "pid:99998",
            Some("t13"),
            None,
            LiveWorkerSlot::Coder,
            "coder-sh",
            "devin",
        );
        let local_repo = json!({
            "name": "wake-hc-child",
            "tasks": collect_tasks_json(&canon),
        });
        let all_workers = vec![lead.clone(), os_coder, sh_coder];
        let leads = vec![&all_workers[0]];
        let mut cache = TaskRepoCache::default();
        let obs = collect_wake_observations(
            &canon,
            &local_repo,
            &[],
            &all_workers,
            &leads,
            &snapshotter,
            &mut cache,
        );
        assert_eq!(obs.len(), 1);
        // t11(term 중복 제거) + t13(sh 래퍼 owner 중복 제거) + t12(bash 래퍼 live 자식) = 정확히 3개!
        assert_eq!(obs[0].active_sub_agents, 3);

        // OS 워커가 0개여도 t11·t12·t13 live 자식 터미널 3개가 그대로 잡혀 sub=0 오탐을 막는다.
        let lead_only = vec![lead];
        let leads2 = vec![&lead_only[0]];
        let obs2 = collect_wake_observations(
            &canon,
            &local_repo,
            &[],
            &lead_only,
            &leads2,
            &snapshotter,
            &mut cache,
        );
        assert_eq!(obs2[0].active_sub_agents, 3);
        assert_eq!(obs2[0].auto_wake_reason(), None);
    }

    #[test]
    fn collect_wake_observations_marks_blocked_leads_inactive_and_skips_auto_wake() {
        use dgate_core::live_sync::{HcExecRunner, LiveSyncOptions};

        let (_d, root) = make_git_repo_with_todo("wake-blocked-lead", "- [ ] task 1\n- [ ] task 2\n");
        let canon = root.canonicalize().unwrap();
        let canon_str = canon.to_string_lossy().into_owned();

        struct MockHc(String);
        impl HcExecRunner for MockHc {
            fn exec(&self, bin: &str, args: &[&str], _timeout_ms: u64) -> Result<String, String> {
                if bin == "hc" && args.first().copied() == Some("ls") {
                    return Ok(self.0.clone());
                }
                Err("not mocked".to_string())
            }
        }
        let ls_json = json!({"terminals": []}).to_string();
        let mut opts = LiveSyncOptions::new(canon.clone());
        opts.exec_runner = Arc::new(MockHc(ls_json));
        opts.proc_lister = Arc::new(|| Some(String::new()));
        let mut snapshotter = LiveSyncSnapshotter::new(opts);
        let _ = snapshotter.tick_now();

        let local_repo = json!({
            "name": "wake-blocked-lead",
            "tasks": collect_tasks_json(&canon),
        });
        let mut cache = TaskRepoCache::default();

        for status in ["blocked", "question", "permission", "auth", "waiting", "needs_input"] {
            let lead = LiveWorkerInfo {
                slot: LiveWorkerSlot::Lead,
                badge: "lead".to_string(),
                short_model: "agy".to_string(),
                model_name: "agy".to_string(),
                address: "t99".to_string(),
                owner_address: None,
                terminal_address: None,
                name: "lead".to_string(),
                cwd: Some(canon_str.clone()),
                repo_tag: "wake-blocked-lead".to_string(),
                activity: String::new(),
                status: Some(status.to_string()),
                turn: None,
                cli: "agy".to_string(),
                model: None,
                effort: None,
                subagent_warning: None,
                recent_io: Vec::new(),
                recent_output: Vec::new(),
            };
            let all_workers = vec![lead];
            let leads = vec![&all_workers[0]];
            let obs = collect_wake_observations(
                &canon,
                &local_repo,
                &[],
                &all_workers,
                &leads,
                &snapshotter,
                &mut cache,
            );
            assert_eq!(obs.len(), 1);
            let cand = obs[0].live_lead.as_ref().expect("lead present");
            assert!(cand.blocked, "status {status} should set blocked=true");
            assert!(!cand.active, "status {status} should set active=false");
            assert_eq!(obs[0].auto_wake_reason(), None, "status {status} must skip auto_wake");
        }

        // 동일 repo root에 blocked 리드와 unblocked 리드가 함께 있으면 unblocked 리드를 우선 선택한다.
        let make_lead = |addr: &str, status: &str| LiveWorkerInfo {
            slot: LiveWorkerSlot::Lead,
            badge: "lead".to_string(),
            short_model: "agy".to_string(),
            model_name: "agy".to_string(),
            address: addr.to_string(),
            owner_address: None,
            terminal_address: None,
            name: addr.to_string(),
            cwd: Some(canon_str.clone()),
            repo_tag: "wake-blocked-lead".to_string(),
            activity: String::new(),
            status: Some(status.to_string()),
            turn: None,
            cli: "agy".to_string(),
            model: None,
            effort: None,
            subagent_warning: None,
            recent_io: Vec::new(),
            recent_output: Vec::new(),
        };
        let multi_workers = vec![make_lead("t_blocked", "blocked"), make_lead("t_idle", "idle")];
        let multi_leads = vec![&multi_workers[0], &multi_workers[1]];
        let multi_obs = collect_wake_observations(
            &canon,
            &local_repo,
            &[],
            &multi_workers,
            &multi_leads,
            &snapshotter,
            &mut cache,
        );
        let chosen = multi_obs[0].live_lead.as_ref().expect("lead present");
        assert_eq!(chosen.address, "t_idle");
        assert!(!chosen.blocked);
        assert!(!chosen.active);
    }

    #[test]
    fn normalize_temp_worker_repo_tags_attributes_tmp_clone_workers_to_owner_lead() {
        use dgate_core::live_sync::{HcExecRunner, LiveSyncOptions};

        let tmp = tempfile::tempdir().expect("tempdir");
        let tmp_clone = tmp.path().join("verify-fresh");
        std::fs::create_dir_all(&tmp_clone).expect("mkdir");
        let tmp_clone_str = tmp_clone.to_string_lossy().into_owned();

        struct MockHc(String);
        impl HcExecRunner for MockHc {
            fn exec(&self, bin: &str, args: &[&str], _timeout_ms: u64) -> Result<String, String> {
                if bin == "hc" && args.first().copied() == Some("ls") {
                    return Ok(self.0.clone());
                }
                Err("not mocked".to_string())
            }
        }
        let ls_json = json!({
            "terminals": [
                {"address": "t155", "agent": "antigravity", "state": "live", "status": "working", "cwd": "/opt/projects/main-ops"},
                {"address": "t7sub", "agent": "dg", "parent": "t155", "state": "live", "cwd": tmp_clone_str}
            ]
        })
        .to_string();
        let mut opts = LiveSyncOptions::new(tmp.path().to_path_buf());
        opts.exec_runner = Arc::new(MockHc(ls_json));
        opts.proc_lister = Arc::new(|| Some(String::new()));
        let mut snapshotter = LiveSyncSnapshotter::new(opts);
        let _ = snapshotter.tick_now();

        let make_w = |addr: &str,
                      owner: Option<&str>,
                      slot: LiveWorkerSlot,
                      cwd: &str,
                      repo_tag: &str| LiveWorkerInfo {
            slot,
            badge: addr.to_string(),
            short_model: "devin".to_string(),
            model_name: "devin".to_string(),
            address: addr.to_string(),
            owner_address: owner.map(str::to_string),
            terminal_address: None,
            name: addr.to_string(),
            cwd: Some(cwd.to_string()),
            repo_tag: repo_tag.to_string(),
            activity: String::new(),
            status: Some("working".to_string()),
            turn: None,
            cli: "devin".to_string(),
            model: None,
            effort: None,
            subagent_warning: None,
            recent_io: Vec::new(),
            recent_output: Vec::new(),
        };

        let mut workers = vec![
            make_w("t155", None, LiveWorkerSlot::Lead, "/opt/projects/main-ops", "main-ops"),
            make_w("pid:1", Some("t155"), LiveWorkerSlot::Coder, &tmp_clone_str, "verify-fresh"),
            make_w("pid:2", Some("t7sub"), LiveWorkerSlot::Coder, &tmp_clone_str, "verify-fresh"),
            make_w("pid:3", Some("t155"), LiveWorkerSlot::Coder, "/opt/projects/real-other", "real-other"),
        ];
        let mut cache = TaskRepoCache::default();
        normalize_temp_worker_repo_tags(&mut workers, &snapshotter, &mut cache);

        assert_eq!(workers[1].repo_tag, "main-ops");
        assert_eq!(workers[2].repo_tag, "main-ops");
        // 임시 경로가 아닌 실제 저장소 워커의 repo_tag는 유지한다.
        assert_eq!(workers[3].repo_tag, "real-other");
        // Windows AppData\Local\Temp 및 verbatim \\?\ 경로도 임시 작업경로로 인식한다.
        assert!(is_temp_workspace_path(r"\\?\C:\Users\runneradmin\AppData\Local\Temp\.tmpABC\verify-fresh"));
        assert!(is_temp_workspace_path(r"C:\Users\dev\AppData\Local\Temp\clone-1"));
        assert!(!is_temp_workspace_path(r"C:\Users\dev\Projects\dgate"));
    }

    #[test]
    fn tasks_endpoint_reads_custom_location() {
        let (_d, root) = make_git_repo_with_todo("delta", "- [ ] root\n");
        std::fs::create_dir_all(root.join("artifacts").join("sprint")).expect("mkdir");
        std::fs::write(root.join("artifacts").join("sprint").join("checklist.md"), "- [x] a\n- [ ] b\n").expect("write");
        let canon = validate_tasks_repo(root.to_str().unwrap()).expect("valid repo");
        // 기본 탐색은 루트 TODO.md, 사용자 지정 위치는 글롭으로 artifacts 쪽을 읽는다.
        assert_eq!(collect_tasks_json(&canon)["source_name"], "TODO.md");
        let tp = read_task_progress_at(&canon, "artifacts/**/*.md").expect("valid spec").expect("found");
        assert_eq!((tp.done, tp.total), (1, 2));
        assert!(read_task_progress_at(&canon, "../x").is_err());
    }

    #[test]
    fn query_param_percent_decodes_path() {
        assert_eq!(query_param(Some("repo=%2Ftmp%2Fa%20b%2F%ED%95%9C%EA%B8%80&x=1"), "repo").as_deref(), Some("/tmp/a b/한글"));
        assert_eq!(query_param(Some("repo=/a+b"), "repo").as_deref(), Some("/a b"));
        assert_eq!(query_param(Some("other=1"), "repo"), None);
        assert_eq!(query_param(None, "repo"), None);
        assert_eq!(percent_decode("100%"), "100%");
    }
}
