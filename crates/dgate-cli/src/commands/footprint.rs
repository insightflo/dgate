//! `dg footprint scan|show` — 파일시스템 발자국 + 워커 범위 감사(읽기전용).
//!
//! - `scan`: 코어 `footprint::scan` → 라이브 워커(`LiveSyncSnapshotter` 1틱, `--no-workers`로 생략) 범위 감사
//!   → `~/.local/state/dgate/footprint/latest.json` 저장 → 한국어 요약 15~25줄.
//! - `show`: `latest.json` 또는 `history.jsonl` 창(`--since 2h`) 출력.
//! 워커의 scope glob은 `.herdr/pipelines/*.json`(워크트리 루트와 본 저장소 둘 다)에서 가져온다.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{json, Value};

use crate::args::{bool_flag, optional_flag, parse_int_flag, ParsedArgs, UsageError};
use crate::util::prelude::*;
use dgate_core::footprint::{
    abbreviate_home, audit_workers, footprint_dir, load_history, load_latest, run_capture,
    save_snapshot, scan, FootprintConfig, FootprintSnapshot, RootStat,
};
use dgate_core::live_sync::{LiveSyncOptions, LiveSyncSnapshotter, LiveWorkerInfo};
use dgate_core::pipeline::PipelineState;

const HELP: &str = "dg footprint scan [--roots a,b] [--since-min 60] [--no-workers] [--json]   (발자국 스캔 + 범위 감사 → latest.json)\n  dg footprint show [--since 2h] [--json]   (최근 스냅숏 또는 히스토리 창 출력)";

pub fn cmd_footprint(sub: Option<&str>, args: &ParsedArgs, json: bool) -> CmdResult {
    match sub {
        Some("scan") => cmd_scan(args, json),
        Some("show") => cmd_show(args, json),
        other => Err(DgError::Usage(UsageError(format!(
            "unknown footprint subcommand: {} (allowed: scan|show)\n{HELP}",
            other.unwrap_or("(missing)")
        )))),
    }
}

fn human_bytes(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < units.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 { format!("{bytes} B") } else { format!("{v:.1} {}", units[i]) }
}

fn human_delta(delta: i64) -> String {
    let sign = if delta >= 0 { "+" } else { "-" };
    format!("{sign}{}", human_bytes(delta.unsigned_abs()))
}

fn parse_roots(raw: Option<&str>) -> Result<Vec<PathBuf>, UsageError> {
    match raw {
        None => Ok(FootprintConfig::default().roots),
        Some(r) => Ok(r
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(|p| {
                if let Some(rest) = p.strip_prefix("~/") {
                    dgate_core::footprint::home_dir().map(|h| h.join(rest)).unwrap_or_else(|| PathBuf::from(p))
                } else {
                    PathBuf::from(p)
                }
            })
            .collect()),
    }
}

/// `2h` / `30m` / `900`(초) → 초.
fn parse_since_window(raw: &str) -> Result<u64, UsageError> {
    let raw = raw.trim();
    let (num, unit) = match raw.chars().last() {
        Some(c) if !c.is_ascii_digit() => (&raw[..raw.len() - 1], c),
        _ => (raw, 's'),
    };
    let n: u64 = num.parse().map_err(|_| UsageError(format!("invalid --since \"{raw}\" (예: 90m, 2h)")))?;
    let mul = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86400,
        _ => return Err(UsageError(format!("invalid --since \"{raw}\" (예: 90m, 2h)"))),
    };
    Ok(n * mul)
}

// ---------------------------------------------------------------------------
// 파이프라인 scope 조회 — 워커 cwd → `.herdr/pipelines/*.json`
// ---------------------------------------------------------------------------

/// serve가 같이 쓴다 — 워커 cwd → `.herdr/pipelines/*.json`의 `scope_glob`.
#[derive(Default)]
pub(crate) struct PipelineScopeLookup {
    /// 저장소 루트 → 파이프라인 상태 목록(None = 조회됐으나 없음). `Fn` 클로저로 넘기므로 RefCell.
    cache: RefCell<HashMap<String, Option<Vec<PipelineState>>>>,
}

impl PipelineScopeLookup {
    /// 저장소 루트 후보: cwd 자체, `git rev-parse --show-toplevel`, 본 저장소(`--git-common-dir`의 부모).
    fn repo_roots(&self, cwd: &Path) -> Vec<PathBuf> {
        let mut roots = vec![cwd.to_path_buf()];
        if let Some(top) = run_capture("git", &["-C", &cwd.to_string_lossy(), "rev-parse", "--show-toplevel"], Duration::from_secs(5)) {
            roots.push(PathBuf::from(top.trim()));
        }
        if let Some(common) = run_capture("git", &["-C", &cwd.to_string_lossy(), "rev-parse", "--git-common-dir"], Duration::from_secs(5)) {
            let common = common.trim();
            // 절대경로면 그대로, 상대경로면 cwd 기준
            let common_path = if Path::new(common).is_absolute() { PathBuf::from(common) } else { cwd.join(common) };
            if let Some(parent) = common_path.parent() {
                roots.push(parent.to_path_buf());
            }
        }
        roots
    }

    fn states(&self, root_key: &str, root: &Path) -> Option<Vec<PipelineState>> {
        if let Some(hit) = self.cache.borrow().get(root_key) {
            return hit.clone();
        }
        let dir = root.join(".herdr/pipelines");
        let mut states = Vec::new();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                if let Ok(raw) = std::fs::read_to_string(&p) {
                    if let Ok(st) = serde_json::from_str::<PipelineState>(&raw) {
                        states.push(st);
                    }
                }
            }
        }
        let hit = if states.is_empty() { None } else { Some(states) };
        self.cache.borrow_mut().insert(root_key.to_string(), hit.clone());
        hit
    }

    pub(crate) fn lookup(&self, w: &LiveWorkerInfo) -> Option<Vec<String>> {
        let cwd = w.cwd.as_deref().map(Path::new)?;
        let cwd_canon = cwd.canonicalize().unwrap_or_else(|_| cwd.to_path_buf());
        for root in self.repo_roots(cwd) {
            let root_key = root.to_string_lossy().into_owned();
            let states = self.states(&root_key, &root)?;
            for st in &states {
                let by_worktree = st.worktree_path.as_deref().map(|wt| {
                    let wt_canon = Path::new(wt).canonicalize().unwrap_or_else(|_| PathBuf::from(wt));
                    wt_canon == cwd_canon || cwd_canon.starts_with(&wt_canon)
                }).unwrap_or(false);
                let hay = format!("{} {} {}", w.name, w.address, w.activity);
                let by_id = hay.contains(&st.fork_id) || hay.contains(&st.run_id);
                if (by_worktree || by_id) && st.scope_glob.as_deref().map(|g| !g.trim().is_empty()).unwrap_or(false) {
                    return Some(vec![st.scope_glob.clone().unwrap_or_default()]);
                }
            }
        }
        None
    }
}

/// 라이브 워커 목록(리드 제외, 저장소 필터 없음). 실패·`--no-workers`면 빈 벡터.
fn live_workers() -> Vec<LiveWorkerInfo> {
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let mut snapshotter = LiveSyncSnapshotter::new(LiveSyncOptions::new(cwd));
    snapshotter.tick_now().workers
}

fn cmd_scan(args: &ParsedArgs, json: bool) -> CmdResult {
    let since_min = parse_int_flag(args, "since-min", 60)? as u64;
    let roots = parse_roots(optional_flag(args, "roots").as_deref())?;
    let prev = load_latest();
    let cfg = FootprintConfig {
        roots,
        prev_marker: prev.as_ref().map(|p| std::time::UNIX_EPOCH + Duration::from_secs(p.at)),
        max_new_files: parse_int_flag(args, "max-new", 60)? as usize,
        since_min,
    };
    let mut snap = scan(&cfg, prev.as_ref());
    let with_workers = !bool_flag(args, "no-workers");
    if with_workers {
        let workers = live_workers();
        let lookup = PipelineScopeLookup::default();
        snap.workers = audit_workers(&snap, &workers, |w| lookup.lookup(w));
    }
    let dir = footprint_dir();
    // 저장 실패는 경고만(요약은 이미 화면에 내야 한다) — 감시가 죽지 않는다.
    if let Err(e) = save_snapshot(&dir, &snap) {
        crate::util::eprint_line(&format!("[dg footprint] 저장 실패: {e}"));
    }
    if json {
        println!("{}", serde_json::to_string(&snap).unwrap_or_else(|_| "{}".to_string()));
        return Ok(0);
    }
    print!("{}", render_summary(&snap, with_workers));
    Ok(0)
}

fn render_summary(snap: &FootprintSnapshot, with_workers: bool) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "[dg footprint] 스캔 {} · {}ms · 기준 {}분 전\n",
        snap.at, snap.duration_ms, (snap.at.saturating_sub(snap.since)) / 60
    ));
    if let Some(d) = &snap.disk {
        out.push_str(&format!(
            "디스크 사용 {} / 여유 {} · fswatch {}\n",
            human_bytes(d.used),
            human_bytes(d.avail),
            if snap.fswatch_running { "감시 중" } else { "꺼짐" }
        ));
    }
    let mut deltas: Vec<&RootStat> = snap.roots.iter().filter(|r| r.delta.is_some()).collect();
    deltas.sort_by_key(|r| std::cmp::Reverse(r.delta.unwrap_or(0)));
    out.push_str(&format!("용량 증감 상위 (루트 {}개, du 실패 {}개):\n", snap.roots.len(), snap.roots.iter().filter(|r| !r.ok).count()));
    for r in deltas.iter().take(5) {
        out.push_str(&format!("  {} {:>10}  {}\n", human_delta(r.delta.unwrap_or(0)), human_bytes(r.bytes), abbreviate_home(&r.path)));
    }
    let mut grew: Vec<&RootStat> = snap.roots.iter().collect();
    grew.sort_by_key(|r| std::cmp::Reverse(r.bytes));
    out.push_str("용량 상위 루트:\n");
    for r in grew.iter().take(5) {
        out.push_str(&format!("  {:>10}  {}\n", human_bytes(r.bytes), abbreviate_home(&r.path)));
    }
    out.push_str(&format!("새 파일 ({}KiB 이상, 최대 {}개):\n", 64, snap.new_files.len()));
    for f in snap.new_files.iter().take(10) {
        out.push_str(&format!("  {:>10}  {}\n", human_bytes(f.bytes), abbreviate_home(&f.path)));
    }
    let mut hot: Vec<(u64, String)> = snap.roots.iter().flat_map(|r| r.new_by_dir.iter().map(move |(d, n)| (*n, format!("{}/{}", abbreviate_home(&r.path), d)))).collect();
    hot.sort_by(|a, b| b.0.cmp(&a.0));
    let hot_text = hot.iter().take(5).map(|(n, d)| format!("{d}({n})")).collect::<Vec<_>>().join(", ");
    out.push_str(&format!("새 파일 몰린 곳: {hot_text}\n"));
    out.push_str(&format!(
        "DB 파일 {}개{}\n",
        snap.db_files.count,
        if snap.db_files.count >= 5 { " ⚠ 5개 이상 누적" } else { "" }
    ));
    for p in snap.db_files.paths.iter().take(5) {
        out.push_str(&format!("  {}\n", abbreviate_home(p)));
    }
    match &snap.docker {
        Some(d) => out.push_str(&format!("docker 컨테이너 {}개 (test 계열 {}개){}\n", d.containers, d.test_like, if d.test_like > 0 { format!(": {}", d.test_names.iter().take(5).cloned().collect::<Vec<_>>().join(", ")) } else { String::new() })),
        None => out.push_str("docker 없음/조회 실패\n"),
    }
    if with_workers {
        if snap.workers.is_empty() {
            out.push_str("워커 범위: 저장소 cwd 워커 없음\n");
        }
        for w in &snap.workers {
            let term = w.terminal.as_deref().unwrap_or("—");
            out.push_str(&format!(
                "{}[{}] 범위 안 {} / 밖 {} / 새 파일 {}{}\n",
                w.name, term, w.in_scope, w.out_of_scope.len(), w.new_files_in_cwd,
                if w.scope.is_empty() { " (scope 없음)".to_string() } else { String::new() }
            ));
            for p in w.out_of_scope.iter().take(5) {
                out.push_str(&format!("    밖: {}\n", p));
            }
        }
    }
    out
}

fn cmd_show(args: &ParsedArgs, json: bool) -> CmdResult {
    let since = parse_since_window(optional_flag(args, "since").as_deref().unwrap_or("2h"))?;
    let dir = footprint_dir();
    let latest = load_latest();
    let history = load_history(&dir, since);
    let mut out = String::new();
    if json {
        println!("{}", json!({ "latest": latest, "history": history, "since_secs": since }).to_string());
        return Ok(0);
    }
    let Some(l) = latest else {
        println!("[dg footprint] 저장된 스냅숏 없음 — `dg footprint scan` 먼저 실행");
        return Ok(0);
    };
    out.push_str(&render_summary(&l, true));
    out.push_str(&format!("히스토리 (최근 {}): {}줄\n", since, history.len()));
    for row in history.iter().take(8) {
        let at = row.get("at").and_then(Value::as_u64).unwrap_or(0);
        let dbf = row.get("db_files").and_then(Value::as_u64).unwrap_or(0);
        let nf = row.get("new_files").and_then(Value::as_u64).unwrap_or(0);
        let docker = row.get("docker").and_then(Value::as_u64);
        out.push_str(&format!("  at={at} new={nf} db={dbf} docker={}\n", docker.map(|d| d.to_string()).unwrap_or_else(|| "-".into())));
    }
    print!("{out}");
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use dgate_core::footprint::compact;

    #[test]
    fn parse_since_window_accepts_units() {
        assert_eq!(parse_since_window("2h").unwrap(), 7200);
        assert_eq!(parse_since_window("30m").unwrap(), 1800);
        assert_eq!(parse_since_window("900").unwrap(), 900);
        assert_eq!(parse_since_window("1d").unwrap(), 86400);
        assert!(parse_since_window("xh").is_err());
        assert!(parse_since_window("5q").is_err());
    }

    #[test]
    fn roots_flag_overrides_defaults_and_expands_home() {
        let roots = parse_roots(Some("/tmp,~/.cache")).unwrap();
        assert_eq!(roots[0], PathBuf::from("/tmp"));
        assert!(roots[1].to_string_lossy().ends_with(".cache") && roots[1].to_string_lossy().starts_with('/'));
        assert!(!parse_roots(None).unwrap().is_empty());
    }

    #[test]
    fn human_sizes_and_delta_signs() {
        assert_eq!(human_bytes(512), "512 B");
        assert_eq!(human_bytes(2048), "2.0 KB");
        assert_eq!(human_bytes(5 * 1024 * 1024 * 1024), "5.0 GB");
        assert_eq!(human_delta(3 * 1024 * 1024), "+3.0 MB");
        assert_eq!(human_delta(-(1024 * 1024)), "-1.0 MB");
        assert_eq!(human_delta(0), "+0 B");
    }

    #[test]
    fn summary_mentions_key_sections() {
        let snap = FootprintSnapshot {
            at: 1000,
            since: 400,
            roots: vec![RootStat { path: "/tmp".into(), bytes: 2 * 1024 * 1024, delta: Some(1024 * 1024), ok: true, ..Default::default() }],
            new_files: vec![dgate_core::footprint::NewFile { path: "/tmp/big.bin".into(), bytes: 1024 * 1024, mtime: 0 }],
            db_files: dgate_core::footprint::DbStat { count: 7, paths: vec!["/tmp/a.db".into()], app_skipped: 0 },
            docker: Some(dgate_core::footprint::DockerStat { containers: 2, test_like: 1, test_names: vec!["t".into()] }),
            disk: Some(dgate_core::footprint::DiskStat { total: 100, used: 60, avail: 40 }),
            workers: vec![],
            duration_ms: 12,
            fswatch_running: true,
        };
        let s = render_summary(&snap, true);
        assert!(s.contains("fswatch 감시 중"));
        assert!(s.contains("+1.0 MB"));
        assert!(s.contains("DB 파일 7개"));
        assert!(s.contains("docker 컨테이너 2개 (test 계열 1개)"));
        assert!(s.contains("워커 범위"));
        assert_eq!(compact(&snap, 0).new_files.len(), 0);
    }
}
