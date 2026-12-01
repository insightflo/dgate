//! `dg settle-orphans` — TTL 초과 고아 fork 정산(dg.ts cmdSettleOrphans 대응).
//! 먼저 `dg reconcile`(hc finished 터미널 ↔ 열린 fork 대조)을 돌려 **끝났지만 닫히지
//! 않은** fork를 exit 코드로 닫고, 그래도 남은 TTL 초과분만 `abandoned`로 정산한다.
//! `--no-hc`면 reconcile을 건너뛴다(hc 부재·오프라인).
use serde_json::json;

use crate::args::ParsedArgs;
use crate::util::prelude::*;
use dgate_core::engine;
use dgate_core::live_sync::{DefaultHcRunner, HcExecRunner, HC_LS_TIMEOUT_MS};
use dgate_core::reconcile;

/// `hc ls --all --json` + `hc get --json <addr>`로 reconcile 1회 — hc 호출 실패는
/// `None`(호출자가 "hc 없음"으로 보고하고 TTL 정산만 한다).
pub fn reconcile_from_hc(db: &rusqlite::Connection, now_ms_value: i64) -> Option<Result<reconcile::ReconcileResult, String>> {
    let runner = DefaultHcRunner;
    let ls = runner.exec("hc", &["ls", "--all", "--json"], HC_LS_TIMEOUT_MS * 4).ok()?;
    Some(reconcile::reconcile_finished_terminals(
        db,
        &ls,
        |addr| runner.exec("hc", &["get", "--json", addr], HC_LS_TIMEOUT_MS * 2),
        now_ms_value,
    ))
}

pub fn cmd_reconcile(args: &ParsedArgs, json: bool) -> CmdResult {
    let db = open_writer(db_flag(args).as_deref())?;
    let res = reconcile_from_hc(&db, now_ms());
    let (human, payload) = match res {
        None => ("[reconcile] hc unavailable — nothing done".to_string(), json!({"cmd": "reconcile", "hc": false})),
        Some(Err(e)) => (format!("[reconcile] failed: {e}"), json!({"cmd": "reconcile", "hc": true, "error": e})),
        Some(Ok(r)) => {
            let closed: Vec<&str> = r.candidates.iter().filter(|c| c.committed).map(|c| c.address.as_str()).collect();
            let human = format!(
                "[reconcile] finished={} closed={} (ok {} · fail {} · rerouted {}) skipped={}",
                r.finished_terminals,
                r.closed_ok + r.closed_fail + r.closed_rerouted,
                r.closed_ok,
                r.closed_fail,
                r.closed_rerouted,
                r.skipped
            );
            let payload = json!({
                "cmd": "reconcile",
                "hc": true,
                "finished_terminals": r.finished_terminals,
                "closed": {"ok": r.closed_ok, "fail": r.closed_fail, "rerouted": r.closed_rerouted},
                "skipped": r.skipped,
                "closed_terminals": closed,
                "candidates": r.candidates.iter().map(|c| json!({
                    "address": c.address, "name": c.name, "fork_id": c.fork_id, "matched_by": c.matched_by,
                    "exit_code": c.exit_code, "outcome": c.outcome, "committed": c.committed, "note": c.note,
                })).collect::<Vec<_>>(),
            });
            (human, payload)
        }
    };
    emit(json, human, &payload);
    Ok(0)
}

pub fn cmd_settle_orphans(args: &ParsedArgs, json: bool) -> CmdResult {
    let db = open_writer(db_flag(args).as_deref())?;
    let skip_hc = crate::args::bool_flag(args, "no-hc");
    let reconciled = if skip_hc { None } else { reconcile_from_hc(&db, now_ms()) };
    let res = engine::settle_orphans(&db, now_ms()).map_err(DgError::Fatal)?;
    let rc = match &reconciled {
        None => "reconcile=skipped".to_string(),
        Some(Err(e)) => format!("reconcile=error({e})"),
        Some(Ok(r)) => format!("reconcile=closed{}", r.closed_ok + r.closed_fail + r.closed_rerouted),
    };
    let human = format!(
        "[settle-orphans] {rc} settled={}{}",
        res.settled,
        if res.fork_ids.is_empty() {
            String::new()
        } else {
            format!(" ({})", res.fork_ids.join(", "))
        }
    );
    emit(
        json,
        human,
        &json!({
            "settled": res.settled,
            "fork_ids": res.fork_ids,
            "reconcile": match &reconciled {
                None => json!(null),
                Some(Err(e)) => json!({"error": e}),
                Some(Ok(r)) => json!({"closed": r.closed_ok + r.closed_fail + r.closed_rerouted, "skipped": r.skipped}),
            },
            "ttl_policy_ms": {"explore": engine::TTL_EXPLORE_MS, "coding": engine::TTL_CODING_MS},
        }),
    );
    Ok(0)
}
