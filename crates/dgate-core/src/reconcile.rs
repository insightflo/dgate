//! `dg reconcile` — hc 터미널 종료 결과를 열린 fork에 반영(TTL 고아 사전 정리).
//!
//! 워커가 `dg wrap` 없이 끝났거나(리드가 `hc run … devin`로 직접 띄움) wrap 프로세스가
//! 커밋 전에 터미널째 죽었을 때, fork는 TTL까지 `open`으로 남아 `abandoned`로 정산된다.
//! 이 모듈은 `hc ls --all --json`의 **finished** 터미널에서 fork id를 찾아(① 라벨
//! `dg.fork=<id>` ② argv의 `--fork <id>` ③ `lease_owner == 터미널 이름`) 아직 살아 있는
//! fork면 exit 코드로 닫는다. 살아 있는 터미널·이미 닫힌 fork는 건드리지 않는다.
//!
//! 원칙: 외부 상태는 힌트일 뿐 — 상태 전이는 `close_fork`의 단일 Tx와 펜스가 맡고, 여기서는
//! 후보 수집과 exit 코드 → outcome 매핑만 한다.

use std::collections::BTreeMap;

use rusqlite::Connection;
use serde_json::Value;

use crate::engine::{self, CloseForkOptions, FailureCause};

/// `hc get --json <addr>` 한 건을 가져오는 함수 — CLI는 `DefaultHcRunner`, 테스트는 목.
pub trait TerminalDetailSource {
    fn get(&self, address: &str) -> Result<String, String>;
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReconcileCandidate {
    pub address: String,
    pub name: Option<String>,
    pub exit_code: Option<i64>,
    pub signal: Option<String>,
    pub fork_id: Option<String>,
    /// fork를 찾은 근거 — `label` | `argv` | `lease_owner`
    pub matched_by: Option<&'static str>,
    pub outcome: Option<&'static str>,
    pub committed: bool,
    /// 닫지 않은 이유 — 이미 닫힘·fork 미발견·펜스 거부 등
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ReconcileResult {
    pub finished_terminals: usize,
    pub closed_ok: usize,
    pub closed_fail: usize,
    pub closed_rerouted: usize,
    pub skipped: usize,
    pub candidates: Vec<ReconcileCandidate>,
}

/// 라벨 키 — `hc run --label dg.fork=<fork_id>` (wrap 없이 띄울 때 리드가 붙인다).
pub const FORK_LABEL: &str = "dg.fork";

/// argv에서 `--fork <id>` / `--fork=<id>`를 찾는다(wrap 커맨드라인).
pub fn fork_id_from_argv(argv: &[String]) -> Option<String> {
    let mut iter = argv.iter().peekable();
    while let Some(a) = iter.next() {
        if a == "--fork" {
            return iter.peek().and_then(|v| normalize_fork_id(v));
        }
        if let Some(rest) = a.strip_prefix("--fork=") {
            return normalize_fork_id(rest);
        }
    }
    None
}

fn normalize_fork_id(v: &str) -> Option<String> {
    let v = v.trim();
    (v.starts_with("fk_") && v.len() >= 8).then(|| v.to_string())
}

/// exit 코드·신호 → (outcome, cause). 0 → ok, 신호 종료는 외인성 rerouted, 그 외 fail.
pub fn outcome_for_exit(
    exit_code: Option<i64>,
    signal: Option<&str>,
) -> (&'static str, Option<FailureCause>) {
    match (exit_code, signal) {
        (Some(0), None) => ("ok", None),
        (_, Some(_)) => ("rerouted", Some(FailureCause::Interrupted)),
        (Some(c), None) if c > 128 => ("rerouted", Some(FailureCause::Interrupted)),
        _ => ("fail", Some(FailureCause::ToolError)),
    }
}

/// `hc ls --all --json` 원문에서 finished 터미널 주소만 추출 — 테스트에서 입력으로 쓴다.
pub fn parse_finished_terminals(
    ls_json: &str,
) -> Vec<(String, Option<String>, Option<i64>, Option<String>)> {
    let Ok(v) = serde_json::from_str::<Value>(ls_json) else {
        return Vec::new();
    };
    let Some(list) = v.get("terminals").and_then(Value::as_array) else {
        return Vec::new();
    };
    list.iter()
        .filter(|t| t.get("state").and_then(Value::as_str) == Some("finished"))
        .filter_map(|t| {
            let addr = t.get("address").and_then(Value::as_str)?;
            Some((
                addr.to_string(),
                t.get("name").and_then(Value::as_str).map(str::to_string),
                t.get("exit_code").and_then(Value::as_i64),
                t.get("signal").and_then(Value::as_str).map(str::to_string),
            ))
        })
        .collect()
}

/// 터미널 상세(`hc get --json`)에서 라벨과 argv를 꺼낸다.
pub fn detail_labels_argv(detail_json: &str) -> (BTreeMap<String, String>, Vec<String>) {
    let mut labels = BTreeMap::new();
    let mut argv = Vec::new();
    let Ok(v) = serde_json::from_str::<Value>(detail_json) else {
        return (labels, argv);
    };
    if let Some(map) = v.get("labels").and_then(Value::as_object) {
        for (k, val) in map {
            let s = match val {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            };
            labels.insert(k.clone(), s);
        }
    }
    if let Some(a) = v.get("argv").and_then(Value::as_array) {
        argv.extend(a.iter().filter_map(Value::as_str).map(str::to_string));
    }
    (labels, argv)
}

/// fork id 후보 해소 — ① 라벨 ② argv ③ lease_owner(터미널 이름). DB 조회는 ③에서만.
fn resolve_fork_id(
    db: &Connection,
    labels: &BTreeMap<String, String>,
    argv: &[String],
    name: Option<&str>,
) -> Option<(String, &'static str)> {
    if let Some(id) = labels.get(FORK_LABEL).and_then(|v| normalize_fork_id(v)) {
        return Some((id, "label"));
    }
    if let Some(id) = fork_id_from_argv(argv) {
        return Some((id, "argv"));
    }
    let name = name.filter(|n| !n.trim().is_empty())?;
    let row: Option<String> = db
        .query_row(
            "SELECT fork_id FROM forks WHERE lease_owner = ?1 AND status IN ('open','waiting_human') ORDER BY created_at_ms DESC LIMIT 1",
            rusqlite::params![name],
            |r| r.get(0),
        )
        .ok();
    row.map(|id| (id, "lease_owner"))
}

/// reconcile 본체 — finished 터미널마다 상세를 가져와 열린 fork를 exit 코드로 닫는다.
/// `get_detail` 실패·파싱 실패는 그 터미널만 건너뛴다(부분 실패가 전체를 막지 않는다).
pub fn reconcile_finished_terminals<F>(
    db: &Connection,
    ls_json: &str,
    mut get_detail: F,
    now_ms: i64,
) -> Result<ReconcileResult, String>
where
    F: FnMut(&str) -> Result<String, String>,
{
    let mut res = ReconcileResult::default();
    for (address, name, exit_code, signal) in parse_finished_terminals(ls_json) {
        res.finished_terminals += 1;
        let (outcome, cause) = outcome_for_exit(exit_code, signal.as_deref());
        let mut cand = ReconcileCandidate {
            address: address.clone(),
            name: name.clone(),
            exit_code,
            signal: signal.clone(),
            fork_id: None,
            matched_by: None,
            outcome: Some(outcome),
            committed: false,
            note: None,
        };
        let detail = match get_detail(&address) {
            Ok(d) => d,
            Err(e) => {
                cand.note = Some(format!("detail_unavailable: {e}"));
                res.skipped += 1;
                res.candidates.push(cand);
                continue;
            }
        };
        let (labels, argv) = detail_labels_argv(&detail);
        let Some((fork_id, by)) = resolve_fork_id(db, &labels, &argv, name.as_deref()) else {
            cand.note = Some("no_fork_reference".into());
            res.skipped += 1;
            res.candidates.push(cand);
            continue;
        };
        cand.fork_id = Some(fork_id.clone());
        cand.matched_by = Some(by);
        let status: Option<String> = db
            .query_row(
                "SELECT status FROM forks WHERE fork_id = ?1",
                rusqlite::params![fork_id],
                |r| r.get(0),
            )
            .ok();
        match status.as_deref() {
            None => cand.note = Some("fork_not_found".into()),
            Some(s) if !engine::is_fork_live_status(s) => {
                cand.note = Some(format!("already_closed:{s}"))
            }
            Some(_) => {
                let reason = format!(
                    "hc_reconcile:exit={}{}",
                    exit_code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "-".into()),
                    signal
                        .as_deref()
                        .map(|s| format!(":{s}"))
                        .unwrap_or_default()
                );
                let r = engine::close_fork(
                    db,
                    &fork_id,
                    outcome,
                    "worker",
                    Some(&reason),
                    &CloseForkOptions {
                        now_ms: Some(now_ms),
                        record_stats: Some(true),
                        expected_gen: None,
                        expected_attempt: None,
                        cause,
                    },
                );
                match r {
                    Ok(cf) if cf.committed => {
                        cand.committed = true;
                        match outcome {
                            "ok" => res.closed_ok += 1,
                            "fail" => res.closed_fail += 1,
                            _ => res.closed_rerouted += 1,
                        }
                    }
                    Ok(cf) => cand.note = Some(cf.reason.unwrap_or("rejected").to_string()),
                    Err(e) => cand.note = Some(format!("close_error: {e}")),
                }
            }
        }
        if !cand.committed {
            res.skipped += 1;
        }
        res.candidates.push(cand);
    }
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{issue_fork, DecisionBasis, IssueForkInput, RouteId};

    fn open_db() -> Connection {
        let conn = Connection::open_in_memory().unwrap();
        crate::db::migrate(&conn, None).unwrap();
        conn
    }

    /// fork를 하나 발행하고 id를 돌려준다(lease_owner는 metadata 규약으로 심는다).
    fn issue(conn: &Connection, lease: Option<&str>) -> String {
        let mut meta = serde_json::Map::new();
        if let Some(l) = lease {
            meta.insert("lease_owner".into(), serde_json::json!(l));
            meta.insert("lease_until_ms".into(), serde_json::json!(9_999_999));
        }
        issue_fork(
            conn,
            &IssueForkInput {
                project_id: "sample/runtime",
                project_label: "sample",
                route: RouteId::FileSelect,
                tool_class: "file_edit",
                decision: "split",
                p_at_gate: 0.5,
                basis_at_gate: DecisionBasis::Prior,
                forced_split: true,
                conversation_id: None,
                ttl_ms: None,
                title: None,
                metadata: Some(&meta),
                now_ms: Some(1000),
            },
        )
        .unwrap()
    }

    fn ls(entries: &[(&str, &str, Option<i64>, Option<&str>, Option<&str>)]) -> String {
        let terminals: Vec<Value> = entries
            .iter()
            .map(|(addr, state, exit, signal, name)| {
                serde_json::json!({"address": addr, "state": state, "exit_code": exit, "signal": signal, "name": name})
            })
            .collect();
        serde_json::json!({ "terminals": terminals }).to_string()
    }

    #[test]
    fn argv_fork_extraction() {
        assert_eq!(
            fork_id_from_argv(&[
                "dg".into(),
                "wrap".into(),
                "--fork".into(),
                "fk_abc12345".into(),
                "--".into()
            ]),
            Some("fk_abc12345".into())
        );
        assert_eq!(
            fork_id_from_argv(&["--fork=fk_abcdef12".into()]),
            Some("fk_abcdef12".into())
        );
        assert_eq!(fork_id_from_argv(&["--fork".into(), "bogus".into()]), None);
        assert_eq!(fork_id_from_argv(&["bash".into()]), None);
    }

    #[test]
    fn exit_mapping() {
        assert_eq!(outcome_for_exit(Some(0), None), ("ok", None));
        assert_eq!(
            outcome_for_exit(Some(1), None),
            ("fail", Some(FailureCause::ToolError))
        );
        assert_eq!(
            outcome_for_exit(Some(143), None),
            ("rerouted", Some(FailureCause::Interrupted))
        );
        assert_eq!(
            outcome_for_exit(None, Some("SIGTERM")),
            ("rerouted", Some(FailureCause::Interrupted))
        );
    }

    #[test]
    fn reconcile_closes_open_forks_by_label_argv_and_lease() {
        let conn = open_db();
        let fk_label = issue(&conn, None);
        let fk_argv = issue(&conn, None);
        let fk_lease = issue(&conn, Some("coder-sample-1"));
        let fk_closed = issue(&conn, None);
        engine::close_fork(
            &conn,
            &fk_closed,
            "ok",
            "worker",
            None,
            &CloseForkOptions::default(),
        )
        .unwrap();
        let ls = ls(&[
            ("t1", "finished", Some(0), None, None),
            ("t2", "finished", Some(2), None, None),
            ("t3", "finished", Some(143), None, Some("coder-sample-1")), // lease_owner = 터미널 이름
            ("t4", "finished", Some(0), None, None),                     // 이미 닫힌 fork
            ("t5", "finished", Some(0), None, None),                     // 참조 없음
            ("t6", "live", Some(0), None, None),                         // 살아 있음 → 대상 아님
        ]);
        let details: BTreeMap<String, String> = BTreeMap::from([
            (
                "t1".to_string(),
                serde_json::json!({"labels": {"dg.fork": fk_label}, "argv": ["devin"]}).to_string(),
            ),
            (
                "t2".to_string(),
                serde_json::json!({"argv": ["dg", "wrap", "--fork", fk_argv, "--", "devin"]})
                    .to_string(),
            ),
            (
                "t3".to_string(),
                serde_json::json!({"argv": ["bash", "-c", "devin"]}).to_string(),
            ),
            (
                "t4".to_string(),
                serde_json::json!({"labels": {"dg.fork": fk_closed}}).to_string(),
            ),
            (
                "t5".to_string(),
                serde_json::json!({"argv": ["zsh"]}).to_string(),
            ),
        ]);
        let res = reconcile_finished_terminals(
            &conn,
            &ls,
            |addr| details.get(addr).cloned().ok_or_else(|| "nf".into()),
            5_000,
        )
        .unwrap();
        assert_eq!(res.finished_terminals, 5, "live 터미널은 세지 않음");
        assert_eq!(
            (res.closed_ok, res.closed_fail, res.closed_rerouted),
            (1, 1, 1)
        );
        let status = |id: &str| -> String {
            conn.query_row(
                "SELECT status FROM forks WHERE fork_id=?1",
                rusqlite::params![id],
                |r| r.get(0),
            )
            .unwrap()
        };
        assert_eq!(status(&fk_label), "ok");
        assert_eq!(status(&fk_argv), "fail");
        assert_eq!(status(&fk_lease), "rerouted");
        let c4 = res.candidates.iter().find(|c| c.address == "t4").unwrap();
        assert!(c4
            .note
            .as_deref()
            .unwrap_or("")
            .starts_with("already_closed"));
        assert_eq!(
            res.candidates
                .iter()
                .find(|c| c.address == "t5")
                .unwrap()
                .note
                .as_deref(),
            Some("no_fork_reference")
        );
        let sample: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM decision_events WHERE fork_id=?1 AND ok=1",
                rusqlite::params![fk_label],
                |r| r.get(0),
            )
            .unwrap_or(0);
        assert_eq!(sample, 1, "닫힘 표본이 decision_events에 남는다");
    }

    #[test]
    fn detail_failure_skips_only_that_terminal() {
        let conn = open_db();
        issue(&conn, None);
        let ls = ls(&[
            ("t1", "finished", Some(0), None, None),
            ("t2", "finished", Some(0), None, None),
        ]);
        let res =
            reconcile_finished_terminals(&conn, &ls, |_| Err("hc down".into()), 5_000).unwrap();
        assert_eq!(res.closed_ok, 0);
        assert_eq!(res.skipped, 2);
        assert!(res.candidates[0]
            .note
            .as_deref()
            .unwrap()
            .starts_with("detail_unavailable"));
    }
}
