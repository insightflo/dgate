//! 파일시스템 발자국(footprint) + 범위 감사 — 주기적 읽기전용 스캔.
//!
//! 목적: (1) 작업이 예상한 곳에서 만들어지는지, (2) 구현이 범위(scope) 밖으로 나갔는지,
//! (3) 예상 밖 위치(예: 테스트 DB 13개 누적)에 뭔가 쌓이는지, (4) 디스크가 어디서 커지는지를
//! 한눈에 보게 한다. `dg footprint scan`과 `dg serve`의 개요 탭이 소비한다.
//!
//! 외부 연결:
//! - `du -skH <root>`(루트별 20초 타임아웃, 병렬) · `docker ps -a` · `df -k /` · `git status`/`git diff`.
//!   전부 실패 시 조용히 생략한다(감시가 죽지 않는다 — §3.5 fail-open).
//! - `~/.local/state/dgate/footprint/latest.json`(원자적 tmp+rename)과 `history.jsonl`(2000줄 상한).
//!
//! 주의:
//! - 스캔은 절대 HTTP 루프 안에서 돌리지 않는다(`du`가 느릴 수 있음) — serve는 전용 스레드에서 돌린다.
//! - 범위 감사(`audit_workers`)는 스캔과 분리 — serve가 매 스냅숏마다 최신 워커 목록으로 다시 계산한다.

use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::live_sync::{LiveWorkerInfo, LiveWorkerSlot};

pub const FOOTPRINT_DIR: &str = ".local/state/dgate/footprint";
/// serve 백그라운드 스캔 주기(15분).
pub const SERVE_SCAN_INTERVAL: Duration = Duration::from_secs(15 * 60);
/// du는 단독이면 3~15초지만 순회와 겹치면 느려진다 — 여유 있게 45초(전체 목표 <60초).
const DU_TIMEOUT: Duration = Duration::from_secs(45);
const GIT_TIMEOUT: Duration = Duration::from_secs(10);
const WALK_BUDGET: Duration = Duration::from_secs(12);
const WALK_ENTRY_CAP: usize = 200_000;
/// 순회 스레드 하나가 맡는 루트 수 — 루트마다 스레드(한 루트 예산 12초가 겹치지 않게).
const WALK_BATCH: usize = 1;
const WALK_DEPTH: usize = 6;
const LARGE_FILE_BYTES: u64 = 64 * 1024;
const NEW_COUNT_CAP: u64 = 10_000;
const HISTORY_CAP: usize = 2000;
const DB_EXTS: [&str; 4] = ["db", "sqlite", "sqlite3", "duckdb"];

// ---------------------------------------------------------------------------
// 설정·데이터 계약 (웹 `/api/footprint`·`/api/snapshot.footprint` 그대로 노출)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub struct FootprintConfig {
    pub roots: Vec<PathBuf>,
    /// 이전 스냅숏 시각(None이면 첫 실행). 새 파일 기준은 `since = min(prev_marker, now - since_min)`이다.
    pub prev_marker: Option<SystemTime>,
    pub max_new_files: usize,
    /// "새 파일" 창의 최소 길이(분). 첫 실행이면 이 길이 전체를 본다.
    pub since_min: u64,
}

impl Default for FootprintConfig {
    fn default() -> Self {
        FootprintConfig { roots: default_roots(), prev_marker: None, max_new_files: 60, since_min: 60 }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RootStat {
    pub path: String,
    pub bytes: u64,
    /// 이전 스냅숏 대비 증감(바이트). 비교 대상 없으면 None.
    pub delta: Option<i64>,
    /// `du` 실패(권한·타임아웃)면 false — bytes는 0으로 신뢰하지 않는다.
    pub ok: bool,
    /// 루트 바로 아래 1단계 하위폴더별 새 파일 수(상위 15개). 루트 직계 파일은 "(files)".
    pub new_by_dir: BTreeMap<String, u64>,
    /// 순회가 시간·항목 한도로 잘렸으면 true(new_by_dir는 하한값).
    pub truncated: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct NewFile {
    pub path: String,
    pub bytes: u64,
    pub mtime: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DbStat {
    pub count: u64,
    /// 최대 30개.
    pub paths: Vec<String>,
    /// macOS 앱 데이터(`~/Library/**` — 메신저 캐시·지식인덱스 등)로 분류돼 집계에서 뺀 DB 수.
    /// 워커·테스트 발자국이 아닌 앱 DB가 "누적" 경고를 못 만들게 한다.
    #[serde(default)]
    pub app_skipped: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DockerStat {
    pub containers: usize,
    /// 이름/이미지에 "test"(대소문자 무시)가 든 컨테이너 수.
    pub test_like: usize,
    pub test_names: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct DiskStat {
    pub total: u64,
    pub used: u64,
    pub avail: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct WorkerAudit {
    pub name: String,
    pub address: String,
    pub terminal: Option<String>,
    pub cwd: String,
    /// 파이프라인 상태에서 가져온 scope glob. 비어 있으면 범위 판정을 하지 않는다(전부 범위 안).
    pub scope: Vec<String>,
    /// 추적 변경(수정·추가·삭제·이름변경) 수.
    pub changed: usize,
    pub untracked_count: usize,
    pub in_scope: usize,
    pub out_of_scope: Vec<String>,
    /// 이번 스냅숏의 new_files 중 cwd 아래 것의 수.
    pub new_files_in_cwd: usize,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct FootprintSnapshot {
    /// 스캔 시작 시각(unix 초).
    pub at: u64,
    /// 새 파일 판정 기준 시각(unix 초).
    pub since: u64,
    pub roots: Vec<RootStat>,
    /// 크기 내림차순, 최대 `max_new_files`(기본 60).
    pub new_files: Vec<NewFile>,
    pub db_files: DbStat,
    /// docker 부재·실패면 None.
    pub docker: Option<DockerStat>,
    /// `df -k /` 실패면 None.
    pub disk: Option<DiskStat>,
    pub workers: Vec<WorkerAudit>,
    pub duration_ms: u64,
    /// `events.jsonl`이 최근 5분 안에 바뀌었는지(fswatch 러너 생존 신호).
    pub fswatch_running: bool,
}

// ---------------------------------------------------------------------------
// 공용 도우미 — 시각·홈·원자적 쓰기·외부 명령
// ---------------------------------------------------------------------------

pub fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn to_unix(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn home_dir() -> Option<PathBuf> {
    dirs::home_dir()
}

/// `/Users/x/y` → `~/y`. 홈 밖 경로는 원문.
pub fn abbreviate_home(path: &str) -> String {
    home_dir()
        .and_then(|h| h.to_str().map(|h| h.to_string()))
        .and_then(|h| path.strip_prefix(&h).map(|r| format!("~{}", r)))
        .unwrap_or_else(|| path.to_string())
}

/// `~/.local/state/dgate/footprint` (macOS `dirs::data_local_dir`은 Application Support라 쓰지 않는다).
pub fn footprint_dir() -> PathBuf {
    home_dir().unwrap_or_else(|| PathBuf::from(".")).join(FOOTPRINT_DIR)
}

/// 원자적 쓰기 — 같은 디렉터리 tmp 파일 뒤 rename(부분 파일 잔류 차단).
pub fn write_atomic(path: &Path, body: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{} 생성 실패: {e}", parent.display()))?;
    }
    let tmp = path.with_extension("tmp");
    fs::write(&tmp, body).map_err(|e| format!("{} 쓰기 실패: {e}", tmp.display()))?;
    fs::rename(&tmp, path).map_err(|e| format!("{} 교체 실패: {e}", path.display()))
}

/// 외부 명령 캡처 — 타임아웃 경과 시 kill하고 None. 출력은 별도 스레드에서 읽어 파이프 막힘을 피한다.
pub fn run_capture(program: &str, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let mut stdout = child.stdout.take()?;
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let mut buf = String::new();
        let _ = stdout.read_to_string(&mut buf);
        let _ = tx.send(buf);
    });
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => {
                let _ = rx.recv_timeout(Duration::from_millis(200));
                return None;
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = rx.recv_timeout(Duration::from_millis(200));
                return None;
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(20)),
            Err(_) => return None,
        }
    }
    rx.recv_timeout(Duration::from_secs(2)).ok()
}

/// `du -skH` 출력의 첫 필드(KiB) → 바이트. 실패·타임아웃은 None. `-H`는 인자 심볼릭 링크(/tmp)만 따른다.
fn du_bytes(root: &Path) -> Option<u64> {
    let out = run_capture("du", &["-skH", &root.to_string_lossy()], DU_TIMEOUT)?;
    out.split_whitespace().next()?.parse::<u64>().ok().map(|kib| kib * 1024)
}

pub fn parse_df_k_output(output: &str) -> Option<DiskStat> {
    let line = output.lines().nth(1)?;
    // 첫 토큰은 파일시스템 장치명(/dev/disk3s5)이라 건넌다.
    let mut it = line.split_whitespace().skip(1);
    let total = it.next()?.parse::<u64>().ok()? * 1024;
    let used = it.next()?.parse::<u64>().ok()? * 1024;
    let avail = it.next()?.parse::<u64>().ok()? * 1024;
    Some(DiskStat { total, used, avail })
}

fn disk_usage() -> Option<DiskStat> {
    parse_df_k_output(&run_capture("df", &["-k", "/"], Duration::from_secs(5))?)
}

/// `docker ps -a --format {{.Names}}\t{{.Image}}\t{{.Status}}` 줄들을 집계한다.
pub fn parse_docker_ps_output(output: &str) -> DockerStat {
    let mut stat = DockerStat::default();
    for line in output.lines().filter(|l| !l.trim().is_empty()) {
        stat.containers += 1;
        let mut cols = line.split('\t');
        let name = cols.next().unwrap_or("").trim().to_string();
        let image = cols.next().unwrap_or("").trim();
        if format!("{name} {image}").to_ascii_lowercase().contains("test") {
            stat.test_like += 1;
            if stat.test_names.len() < 20 {
                stat.test_names.push(name);
            }
        }
    }
    stat
}

fn docker_stat() -> Option<DockerStat> {
    let out = run_capture(
        "docker",
        &["ps", "-a", "--format", "{{.Names}}\t{{.Image}}\t{{.Status}}"],
        Duration::from_secs(5),
    )?;
    Some(parse_docker_ps_output(&out))
}

fn is_db_file(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .map(|e| DB_EXTS.contains(&e.to_ascii_lowercase().as_str()))
        .unwrap_or(false)
}

/// macOS 앱 데이터 경로 판정 — `<home>/Library/…` (컨테이너·Application Support·Caches 모두 포함).
/// 경로에 `/Library/` 세그먼트가 있으면 홈 기준 정규화 없이도 앱 데이터로 본다(테스트·이식성).
pub fn is_app_data_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.contains("/Library/") || s.starts_with("Library/")
}

/// 최근 5분 안에 수정된 `events.jsonl` = fswatch 러너 생존 신호.
pub fn fswatch_alive(dir: &Path) -> bool {
    let modified = fs::metadata(dir.join("events.jsonl")).and_then(|m| m.modified()).map(to_unix).ok();
    matches!(modified, Some(t) if unix_now().saturating_sub(t) < 300)
}

/// 루트 기준 상대경로의 1단계 구성요소. 루트 직계 파일은 "(files)".
pub fn top_level_subdir(rel: &str) -> String {
    match rel.split_once(['/', '\\']) {
        Some((head, _)) if !head.is_empty() => head.to_string(),
        _ => "(files)".to_string(),
    }
}

/// `~/Projects` 아래(깊이 ≤ 3) `.herdr`+`.git`이 있는 저장소들의 `git worktree list --porcelain` 경로.
/// 저장소가 8개를 넘거나 projects_dir이 없으면 빈 벡터(루트 폭발 방지).
pub fn herdr_worktree_roots(projects_dir: Option<&Path>) -> Vec<PathBuf> {
    let Some(projects) = projects_dir else { return Vec::new() };
    if !projects.is_dir() {
        return Vec::new();
    }
    let mut repos: Vec<PathBuf> = Vec::new();
    let mut stack: Vec<(PathBuf, usize)> = vec![(projects.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        if repos.len() > 8 {
            return Vec::new();
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let p = entry.path();
            let hidden = p.file_name().and_then(|n| n.to_str()).map(|n| n.starts_with('.')).unwrap_or(true);
            if hidden || !p.is_dir() {
                continue;
            }
            if p.join(".herdr").is_dir() && p.join(".git").exists() {
                repos.push(p);
            } else if depth < 3 {
                stack.push((p, depth + 1));
            }
        }
    }
    let mut roots = Vec::new();
    for repo in &repos {
        if let Some(out) = run_capture(
            "git",
            &["-C", &repo.to_string_lossy(), "worktree", "list", "--porcelain"],
            Duration::from_secs(5),
        ) {
            roots.extend(out.lines().filter_map(|l| l.strip_prefix("worktree ")).map(PathBuf::from));
        }
    }
    roots.sort();
    roots.dedup();
    roots
}

/// 기본 루트 — `$TMPDIR`·/tmp·상태·캐시·설정·다운로드 + `~/Projects` herdr 저장소의 워크트리(중복 제거).
/// macOS 대형 시스템 앱 트리(`Library/Application Support`·`Library/Containers`·`Library/Caches`)는
/// 스캔당 ~14초 I/O와 비개발 앱 노이즈를 유발하므로 기본 제외하며 `DGATE_FOOTPRINT_INCLUDE_LIBRARY=1`로 opt-in.
pub fn default_roots() -> Vec<PathBuf> {
    let mut candidates: Vec<PathBuf> = std::env::var_os("TMPDIR").map(PathBuf::from).into_iter().collect();
    candidates.push(PathBuf::from("/tmp"));
    let include_library = std::env::var("DGATE_FOOTPRINT_INCLUDE_LIBRARY")
        .ok()
        .map(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
        .unwrap_or(false);
    if let Some(h) = home_dir() {
        for rel in [".local/state", ".cache", ".config", "Downloads"] {
            candidates.push(h.join(rel));
        }
        if include_library {
            for rel in ["Library/Caches", "Library/Application Support", "Library/Containers"] {
                candidates.push(h.join(rel));
            }
        }
    }
    candidates.extend(herdr_worktree_roots(home_dir().as_deref().map(|h| h.join("Projects")).as_deref()));
    let mut out: Vec<PathBuf> = Vec::new();
    for c in candidates {
        let key = c.to_string_lossy().trim_end_matches('/').to_string();
        if !key.is_empty() && !out.iter().any(|o| o.to_string_lossy() == key) {
            out.push(PathBuf::from(key));
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 스캔
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Walk {
    large: Vec<NewFile>,
    db: Vec<String>,
    /// `~/Library/**` 아래 DB — 집계에서 뺀다(앱 캐시·시스템 인덱스).
    db_app_skipped: u64,
    /// `since` 이후 수정된 전체 파일 수(크기 무관) — 10k까지만 센다.
    new_total: u64,
    by_dir: BTreeMap<String, u64>,
    truncated: bool,
}

/// 한 루트를 깊이 ≤ 6까지 순회해 `since` 이후 수정된 파일을 모은다. 심볼릭 링크는 건너뛴다.
/// 루트당 6초·20만 항목 한도 — 넘으면 `truncated`로 표시하고 멈춘다(대형 캐시 디렉터리 방어).
fn walk_root(root: &Path, since: u64) -> Walk {
    let mut w = Walk::default();
    let deadline = Instant::now() + WALK_BUDGET;
    let mut visited = 0usize;
    let mut stack: Vec<(PathBuf, usize)> = vec![(root.to_path_buf(), 0)];
    while let Some((dir, depth)) = stack.pop() {
        if Instant::now() > deadline || visited > WALK_ENTRY_CAP {
            w.truncated = true;
            break;
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            visited += 1;
            if visited > WALK_ENTRY_CAP {
                w.truncated = true;
                break;
            }
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else { continue };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                if depth < WALK_DEPTH {
                    stack.push((p, depth + 1));
                }
                continue;
            }
            let mtime = meta.modified().map(to_unix).unwrap_or(0);
            if mtime <= since {
                continue;
            }
            if w.new_total < NEW_COUNT_CAP {
                w.new_total += 1;
                let rel = p.strip_prefix(root).map(|r| r.to_string_lossy().into_owned()).unwrap_or_default();
                *w.by_dir.entry(top_level_subdir(&rel)).or_insert(0) += 1;
            }
            let bytes = meta.len();
            if bytes >= LARGE_FILE_BYTES {
                w.large.push(NewFile { path: p.to_string_lossy().into_owned(), bytes, mtime });
            }
            if is_db_file(&p) {
                if is_app_data_path(&p) {
                    w.db_app_skipped += 1;
                } else if w.db.len() < 30 {
                    w.db.push(p.to_string_lossy().into_owned());
                }
            }
        }
    }
    w
}

fn top_n(map: BTreeMap<String, u64>, n: usize) -> BTreeMap<String, u64> {
    let mut items: Vec<(String, u64)> = map.into_iter().collect();
    items.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    items.into_iter().take(n).collect()
}

/// 파일시스템 스캔 — `du`(루트별 병렬) + 새 파일 순회 + DB 파일 + docker + df + fswatch 신호.
/// 워커 범위 감사(`workers`)는 여기서 채우지 않는다 — [`audit_workers`] 참고.
pub fn scan(cfg: &FootprintConfig, prev: Option<&FootprintSnapshot>) -> FootprintSnapshot {
    let started = Instant::now();
    let now = unix_now();
    let since = match cfg.prev_marker.map(to_unix) {
        Some(p) => p.min(now.saturating_sub(cfg.since_min * 60)),
        None => now.saturating_sub(cfg.since_min * 60),
    };

    // du — 루트마다 스레드(동시 8개)로 돌려 전체 시간을 가장 느린 루트 하나로 끝낸다.
    let roots = cfg.roots.clone();
    let queue = Arc::new(Mutex::new(roots.iter().cloned().collect::<VecDeque<_>>()));
    let (tx, rx) = mpsc::channel::<(PathBuf, Option<u64>)>();
    let pending = roots.len();
    let threads: Vec<_> = (0..pending.min(8))
        .map(|_| {
            let tx = tx.clone();
            let queue = Arc::clone(&queue);
            std::thread::spawn(move || loop {
                let next = queue.lock().ok().and_then(|mut q| q.pop_front());
                let Some(root) = next else { return };
                let _ = tx.send((root.clone(), du_bytes(&root)));
            })
        })
        .collect();
    drop(tx);

    let docker = docker_stat();
    if std::env::var_os("DG_FOOTPRINT_DEBUG").is_some() {
        eprintln!("[footprint] docker done at {}ms", started.elapsed().as_millis());
    }
    // 순회도 루트별 스레드(동시 8개) — 큰 루트가 여럿이어도 가장 느린 하나의 시간으로 끝낸다.
    let walk_roots: Vec<PathBuf> = roots.clone();
    let walk_handles: Vec<std::thread::JoinHandle<Vec<(String, Walk)>>> = walk_roots
        .chunks(WALK_BATCH)
        .map(|chunk| {
            let chunk = chunk.to_vec();
            std::thread::spawn(move || {
                chunk.iter().map(|r| (r.to_string_lossy().into_owned(), walk_root(r, since))).collect::<Vec<_>>()
            })
        })
        .collect();
    let fswatch = fswatch_alive(&footprint_dir());
    let disk = disk_usage();

    let mut walks: BTreeMap<String, Walk> = BTreeMap::new();
    for h in walk_handles {
        if let Ok(pairs) = h.join() {
            walks.extend(pairs);
        }
    }
    if std::env::var_os("DG_FOOTPRINT_DEBUG").is_some() {
        eprintln!("[footprint] walks done at {}ms", started.elapsed().as_millis());
    }
    let mut du_result: BTreeMap<String, Option<u64>> = BTreeMap::new();
    for _ in 0..pending {
        if let Ok((root, bytes)) = rx.recv_timeout(DU_TIMEOUT + Duration::from_secs(5)) {
            du_result.insert(root.to_string_lossy().into_owned(), bytes);
        }
    }
    for t in threads {
        let _ = t.join();
    }
    if std::env::var_os("DG_FOOTPRINT_DEBUG").is_some() {
        eprintln!("[footprint] du done at {}ms (ok {}/{})", started.elapsed().as_millis(), du_result.values().filter(|v| v.is_some()).count(), pending);
    }

    let mut new_files: Vec<NewFile> = Vec::new();
    let mut db_paths: Vec<String> = Vec::new();
    let mut db_app_skipped: u64 = 0;
    let roots_json: Vec<RootStat> = roots
        .iter()
        .map(|root| {
            let key = root.to_string_lossy().into_owned();
            let w = walks.remove(&key).unwrap_or_default();
            new_files.extend(w.large.iter().cloned());
            db_paths.extend(w.db.iter().cloned());
            db_app_skipped += w.db_app_skipped;
            let bytes = du_result.get(&key).copied().flatten();
            let prev_bytes = prev.and_then(|p| p.roots.iter().find(|r| r.path == key && r.ok)).map(|r| r.bytes);
            RootStat {
                path: key.clone(),
                bytes: bytes.unwrap_or(0),
                delta: match (bytes, prev_bytes) {
                    (Some(b), Some(p)) => Some(b as i64 - p as i64),
                    _ => None,
                },
                ok: bytes.is_some(),
                new_by_dir: top_n(w.by_dir, 15),
                truncated: w.truncated,
            }
        })
        .collect();
    new_files.sort_by(|a, b| b.bytes.cmp(&a.bytes).then(a.path.cmp(&b.path)));
    new_files.truncate(cfg.max_new_files);
    db_paths.sort();
    db_paths.dedup();
    let db_files = DbStat {
        count: db_paths.len() as u64,
        paths: db_paths.into_iter().take(30).collect(),
        app_skipped: db_app_skipped,
    };

    FootprintSnapshot {
        at: now,
        since,
        roots: roots_json,
        new_files,
        db_files,
        docker,
        disk,
        workers: Vec::new(),
        duration_ms: started.elapsed().as_millis() as u64,
        fswatch_running: fswatch,
    }
}

// ---------------------------------------------------------------------------
// 영속화 — latest.json(원자적) + history.jsonl(2000줄 상한)
// ---------------------------------------------------------------------------

/// `latest.json` 저장 + `history.jsonl` 한 줄 추가. 감시용이라 실패는 Err 문자열로만 돌려준다.
pub fn save_snapshot(dir: &Path, snap: &FootprintSnapshot) -> Result<(), String> {
    let latest = serde_json::to_string_pretty(snap).map_err(|e| e.to_string())?;
    write_atomic(&dir.join("latest.json"), &latest)?;
    let line = serde_json::json!({
        "at": snap.at,
        "roots": snap.roots.iter().map(|r| serde_json::json!({"path": r.path, "bytes": r.bytes, "delta": r.delta})).collect::<Vec<_>>(),
        "new_files": snap.new_files.len(),
        "db_files": snap.db_files.count,
        "docker": snap.docker.as_ref().map(|d| d.containers),
    });
    append_history_capped(&dir.join("history.jsonl"), &line.to_string())
}

fn append_history_capped(path: &Path, line: &str) -> Result<(), String> {
    let existing = fs::read_to_string(path).unwrap_or_default();
    let mut lines: Vec<&str> = existing.lines().filter(|l| !l.trim().is_empty()).collect();
    lines.push(line);
    let overflow = lines.len().saturating_sub(HISTORY_CAP);
    write_atomic(path, &format!("{}\n", lines[overflow..].join("\n")))
}

pub fn load_latest() -> Option<FootprintSnapshot> {
    load_latest_from(&footprint_dir())
}

pub fn load_latest_from(dir: &Path) -> Option<FootprintSnapshot> {
    let raw = fs::read_to_string(dir.join("latest.json")).ok()?;
    serde_json::from_str(&raw).ok()
}

/// `history.jsonl`에서 `now - since_secs` 이후 줄(최신순).
pub fn load_history(dir: &Path, since_secs: u64) -> Vec<Value> {
    let raw = fs::read_to_string(dir.join("history.jsonl")).unwrap_or_default();
    let now = unix_now();
    let mut rows: Vec<Value> = raw
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|v| v.get("at").and_then(Value::as_u64).map(|a| now.saturating_sub(a) <= since_secs).unwrap_or(false))
        .collect();
    rows.reverse();
    rows
}

// ---------------------------------------------------------------------------
// 범위 감사
// ---------------------------------------------------------------------------

/// 최소 glob 매처 — `*`는 `/` 아닌 임의 문자, `**`는 임의(`/` 포함), `?`는 `/` 아닌 한 글자.
/// 파이프라인 `--scope`와 같은 의미로 패턴 자체 또는 `<패턴>/**`가 걸리면 범위 안이다.
pub fn glob_match(pattern: &str, path: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let s: Vec<char> = path.chars().collect();
    glob_go(&p, &s)
        || glob_go(&format!("{pattern}/**").chars().collect::<Vec<_>>(), &s)
        || (pattern.starts_with("**/") && glob_go(&pattern[3..].chars().collect::<Vec<_>>(), &s))
}

fn glob_go(p: &[char], s: &[char]) -> bool {
    match p.first() {
        None => s.is_empty(),
        Some('*') if p.get(1) == Some(&'*') => {
            let rest = &p[2..];
            if rest.is_empty() {
                return true;
            }
            (0..=s.len()).any(|i| glob_go(rest, &s[i..]))
        }
        Some('*') => {
            let rest = &p[1..];
            for i in 0..=s.len() {
                if i > 0 && s[i - 1] == '/' {
                    break;
                }
                if glob_go(rest, &s[i..]) {
                    return true;
                }
            }
            false
        }
        Some('?') => match s.first() {
            Some(c) if *c != '/' => glob_go(&p[1..], &s[1..]),
            _ => false,
        },
        Some(c) => s.first() == Some(c) && glob_go(&p[1..], &s[1..]),
    }
}

/// glob 목록이 있으면 그중 하나라도 맞아야 범위 안. glob 없음 = 판정 안 함(전부 범위 안).
pub fn in_scope(globs: &[String], path: &str) -> bool {
    globs.is_empty() || globs.iter().any(|g| glob_match(g, path))
}

/// `git status --porcelain=v1 -z -uall` 출력(-uall: 미추적 디렉터리를 파일 단위로) → (추적 변경 경로, 미추적 경로). 이름변경·복사는 새 경로만 센다.
pub fn parse_porcelain_z(output: &str) -> (Vec<String>, Vec<String>) {
    let mut changed = Vec::new();
    let mut untracked = Vec::new();
    let mut it = output.split('\0');
    while let Some(entry) = it.next() {
        if entry.len() < 3 {
            continue;
        }
        // porcelain v1: `XY PATH` — -z는 경로를 NUL로 끝내고 따옴표·`->`를 쓰지 않는다.
        let (status, path) = entry.split_at(2);
        let path = path.trim_start().to_string();
        if status.starts_with('R') || status.starts_with('C') {
            let _ = it.next();
        }
        if status == "??" {
            untracked.push(path);
        } else if !path.is_empty() && !changed.contains(&path) {
            changed.push(path);
        }
    }
    (changed, untracked)
}

fn is_git_repo(cwd: &Path) -> bool {
    cwd.join(".git").exists()
}

fn git_at(cwd: &Path, args: &[&str]) -> Option<String> {
    let cwd_s = cwd.to_string_lossy().into_owned();
    let mut full = vec!["-C", cwd_s.as_str()];
    full.extend(args);
    run_capture("git", &full, GIT_TIMEOUT)
}

/// (추적 변경 = status + `diff --name-only HEAD` 합집합, 미추적). 저장소가 아니면 None.
pub fn git_changed_paths(cwd: &Path) -> Option<(Vec<String>, Vec<String>)> {
    let status = git_at(cwd, &["status", "--porcelain=v1", "-z", "-uall"])?;
    let (mut changed, untracked) = parse_porcelain_z(&status);
    if let Some(diff) = git_at(cwd, &["diff", "--name-only", "HEAD"]) {
        for p in diff.lines().map(str::trim).filter(|p| !p.is_empty()) {
            if !changed.contains(&p.to_string()) {
                changed.push(p.to_string());
            }
        }
    }
    Some((changed, untracked))
}

/// 워커 범위 감사 — 리드가 아니고 cwd가 git 저장소인 워커마다 변경 경로를 scope glob과 대조한다.
/// `pipelines_dir_lookup`은 파이프라인 상태(`.herdr/pipelines`)에서 scope glob을 가져온다(None/빈 벡터 = 범위 없음).
pub fn audit_workers(
    snapshot: &FootprintSnapshot,
    workers: &[LiveWorkerInfo],
    pipelines_dir_lookup: impl Fn(&LiveWorkerInfo) -> Option<Vec<String>>,
) -> Vec<WorkerAudit> {
    let mut out = Vec::new();
    for w in workers {
        if w.slot == LiveWorkerSlot::Lead {
            continue;
        }
        let Some(cwd) = w.cwd.as_deref().map(Path::new) else { continue };
        if !is_git_repo(cwd) {
            continue;
        }
        let scope = pipelines_dir_lookup(w).unwrap_or_default();
        let (changed, untracked) = git_changed_paths(cwd).unwrap_or_default();
        let mut out_of_scope = Vec::new();
        let mut in_scope_count = 0usize;
        for p in changed.iter().chain(untracked.iter()) {
            let rel = p.strip_prefix("./").unwrap_or(p);
            if in_scope(&scope, rel) {
                in_scope_count += 1;
            } else {
                out_of_scope.push(p.clone());
            }
        }
        let cwd_prefix = format!("{}/", cwd.to_string_lossy().trim_end_matches('/'));
        out.push(WorkerAudit {
            name: w.name.clone(),
            address: w.address.clone(),
            terminal: w.terminal_address.clone(),
            cwd: cwd.to_string_lossy().into_owned(),
            scope,
            changed: changed.len(),
            untracked_count: untracked.len(),
            in_scope: in_scope_count,
            out_of_scope,
            new_files_in_cwd: snapshot.new_files.iter().filter(|f| f.path.starts_with(&cwd_prefix)).count(),
        });
    }
    out
}

/// `/api/snapshot`용 축약본 — new_files를 상위 `max`개로 자르고 나머지는 그대로.
pub fn compact(snapshot: &FootprintSnapshot, max_new_files: usize) -> FootprintSnapshot {
    let mut c = snapshot.clone();
    c.new_files.truncate(max_new_files);
    c
}

// ---------------------------------------------------------------------------
// 테스트 — 임시 디렉터리는 std temp_dir + 고유 태그(새 dev 의존성 없음)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dgate-footprint-{tag}-{}-{}", std::process::id(), unix_now()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn write(path: &Path, body: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    fn worker(name: &str, cwd: Option<&str>) -> LiveWorkerInfo {
        LiveWorkerInfo {
            slot: LiveWorkerSlot::Coder,
            badge: String::new(),
            short_model: String::new(),
            model_name: String::new(),
            address: format!("t{name}"),
            owner_address: None,
            terminal_address: Some(format!("t{name}")),
            name: name.to_string(),
            cwd: cwd.map(|c| c.to_string()),
            repo_tag: "repo".to_string(),
            activity: String::new(),
            status: None,
            turn: None,
            cli: "pi".to_string(),
            model: None,
            effort: None,
            subagent_warning: None,
            recent_io: Vec::new(),
            recent_output: Vec::new(),
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .args(["-c", "user.name=t", "-c", "user.email=t@t"])
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?} failed: {}", String::from_utf8_lossy(&out.stderr));
    }

    #[test]
    fn glob_matcher_handles_star_doublestar_and_question() {
        assert!(glob_match("src/*.ts", "src/app.ts"));
        assert!(!glob_match("src/*.ts", "src/deep/x.ts"));
        // scope glob은 `<패턴>/**`도 포함(파이프라인 path_in_scope와 동일) — `src/*`는 src 아래 전체가 범위 안.
        assert!(glob_match("src/*", "src/a/b"));
        assert!(!glob_match("src/*", "srcx/a"));
        assert!(glob_match("**/*.rs", "a/b/c.rs"));
        assert!(glob_match("**/*.rs", "c.rs"));
        assert!(glob_match("crates/**", "crates/a/b.rs"));
        assert!(glob_match("a/?/c", "a/b/c"));
        assert!(!glob_match("a/?/c", "a/bb/c"));
        assert!(in_scope(&[], "anything"));
        let globs = vec!["crates/*".to_string()];
        assert!(in_scope(&globs, "crates/x/y.rs"));
        assert!(!in_scope(&globs, "docs/x.md"));
    }

    #[test]
    fn out_of_scope_with_a_temp_git_repo() {
        let dir = tmp_dir("git");
        write(&dir.join("keep.txt"), b"keep");
        git(&dir, &["init", "-q"]);
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "init"]);
        write(&dir.join("crates/new.rs"), b"fn main() {}\n");
        write(&dir.join("docs/other.md"), b"outside\n");
        fs::write(dir.join("keep.txt"), b"changed").unwrap();
        let snap = FootprintSnapshot::default();
        let w = worker("w1", dir.to_str());
        let audits = audit_workers(&snap, &[w], |_| Some(vec!["crates/*".to_string()]));
        assert_eq!(audits.len(), 1);
        let a = &audits[0];
        assert_eq!(a.changed, 1, "keep.txt 수정");
        assert_eq!(a.untracked_count, 2);
        assert_eq!(a.in_scope, 1, "crates/new.rs만 범위 안");
        assert_eq!(a.out_of_scope, vec!["keep.txt".to_string(), "docs/other.md".to_string()]);

        // scope 없음 = 전부 범위 안
        let w = worker("w2", dir.to_str());
        let audits = audit_workers(&snap, &[w], |_| None);
        assert!(audits[0].out_of_scope.is_empty());
        assert_eq!(audits[0].in_scope, 3);

        // 리드·비저장소 cwd는 건너뛴다
        let mut lead = worker("lead", dir.to_str());
        lead.slot = LiveWorkerSlot::Lead;
        let nongit = tmp_dir("nongit");
        let audits = audit_workers(&snap, &[lead, worker("w3", nongit.to_str())], |_| None);
        assert!(audits.is_empty());
        let _ = fs::remove_dir_all(dir);
        let _ = fs::remove_dir_all(nongit);
    }

    #[test]
    fn new_by_dir_groups_top_level_subdirs_and_sizes() {
        let dir = tmp_dir("walk");
        let big = vec![b'x'; 70 * 1024];
        write(&dir.join("alpha/a.bin"), &big);
        write(&dir.join("alpha/b.txt"), b"small");
        write(&dir.join("beta/c.bin"), &big);
        write(&dir.join("top.db"), b"small db");
        let w = walk_root(&dir, unix_now().saturating_sub(60));
        assert!(!w.truncated);
        assert_eq!(w.by_dir.get("alpha"), Some(&2));
        assert_eq!(w.by_dir.get("beta"), Some(&1));
        assert_eq!(w.by_dir.get("(files)"), Some(&1));
        assert_eq!(w.large.len(), 2, "64KiB 이상만 large");
        assert_eq!(w.db, vec![dir.join("top.db").to_string_lossy().into_owned()]);
        assert_eq!(top_level_subdir("alpha/a.bin"), "alpha");
        assert_eq!(top_level_subdir("top.db"), "(files)");

        // since 이후 수정된 파일이 없으면 비어 있다
        let w = walk_root(&dir, unix_now() + 10);
        assert!(w.by_dir.is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn app_data_db_is_not_counted_as_footprint() {
        assert!(is_app_data_path(Path::new("/Users/x/Library/Application Support/com.example.App/memories.db")));
        assert!(is_app_data_path(Path::new("/Users/x/Library/Containers/com.example.Messenger/Data/Library/Caches/Cache.db")));
        assert!(!is_app_data_path(Path::new("/var/folders/ab/T/qa-receipt-1/pg_wal/x.db")));
        assert!(!is_app_data_path(Path::new("/Users/x/Projects/sample/app.db")));
    }

    #[test]
    fn parse_df_and_docker_outputs() {
        let df = parse_df_k_output("Filesystem 1024-blocks Used Available Capacity iused ifree %iused Mounted\n/dev/disk3s5 100 40 55 42% 1 2 3 /\n").unwrap();
        assert_eq!((df.total, df.used, df.avail), (102400, 40960, 56320));
        assert!(parse_df_k_output("garbage").is_none());
        let d = parse_docker_ps_output("api_db\tpostgres:16\tUp\nfoo-test-1\tpg:16\tUp 2 hours\nTest_web\timg\tCreated\n");
        assert_eq!((d.containers, d.test_like), (3, 2));
        assert_eq!(d.test_names, vec!["foo-test-1".to_string(), "Test_web".to_string()]);
    }

    #[test]
    fn missing_binary_returns_none_and_history_is_capped() {
        assert!(run_capture("dgate-definitely-missing-binary", &[], Duration::from_secs(1)).is_none());
        // docker가 있어도 없어도 None/Some 어느 쪽이든 패닉 없이 통과해야 한다.
        let _ = docker_stat();
        let dir = tmp_dir("hist");
        let path = dir.join("history.jsonl");
        for i in 0..(HISTORY_CAP + 5) {
            append_history_capped(&path, &format!("{{\"at\":{i}}}")).unwrap();
        }
        let lines = fs::read_to_string(&path).unwrap().lines().count();
        assert_eq!(lines, HISTORY_CAP);
        assert!(fs::read_to_string(&path).unwrap().starts_with("{\"at\":5}"));
        let snap = FootprintSnapshot { at: 42, disk: Some(DiskStat { total: 1, used: 1, avail: 0 }), ..Default::default() };
        save_snapshot(&dir, &snap).unwrap();
        assert_eq!(load_latest_from(&dir).unwrap().disk.unwrap().total, 1);
        assert_eq!(load_history(&dir, u64::MAX).len(), HISTORY_CAP, "2000줄 상한 안에서 전부");
        assert!(load_history(&dir, 60).is_empty(), "at이 now보다 훨씬 전이라 창 밖");
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn compact_truncates_new_files_only() {
        let snap = FootprintSnapshot {
            new_files: (0..40).map(|i| NewFile { path: format!("{i}"), bytes: i, mtime: 0 }).collect(),
            roots: vec![RootStat { path: "r".into(), bytes: 1, ..Default::default() }],
            ..Default::default()
        };
        let c = compact(&snap, 30);
        assert_eq!(c.new_files.len(), 30);
        assert_eq!(c.roots.len(), 1);
    }
}
