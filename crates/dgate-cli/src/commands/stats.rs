//! `dg stats` — 읽기전용 비용·타이밍 통계(dg.ts cmdStats 대응).
//!
//! PB-2.5: `readOnly: true` 연결만 사용하고 `settle_orphans`를 절대 호출하지
//! 않는다(v1 DB 파일 불변).
use std::path::PathBuf;

use serde_json::{json, Map, Value};

use crate::args::{optional_flag, parse_int_flag, ParsedArgs, UsageError};
use crate::util::prelude::*;
use dgate_core::stats::{
    compute_cost_stats, compute_savings_stats, compute_timing_stats, CostStatsOptions,
    SavingsStatsOptions, TimingStatsOptions,
};

fn cost_json(c: &dgate_core::stats::CostStatsResult) -> Value {
    fn bucket(b: &dgate_core::stats::CostStatusBucket) -> Value {
        json!({
            "events": b.events,
            "input_tokens": b.input_tokens,
            "output_tokens": b.output_tokens,
            "cache_read_tokens": b.cache_read_tokens,
            "cache_write_tokens": b.cache_write_tokens,
            "usd": b.usd,
        })
    }
    json!({
        "schema_v1": c.schema_v1,
        "total_events": c.total_events,
        "by_status": {
            "reported": c.by_status.reported,
            "estimated": c.by_status.estimated,
            "unknown": c.by_status.unknown,
        },
        "per_status": {
            "reported": bucket(&c.per_status.reported),
            "estimated": bucket(&c.per_status.estimated),
            "unknown": bucket(&c.per_status.unknown),
        },
        "reported_usd": c.reported_usd,
        "estimated_usd": c.estimated_usd,
        "known_usd": c.known_usd,
        "unknown_events": c.unknown_events,
        "unpriced_token_events": c.unpriced_token_events,
        "unknown_ratio": if c.total_events > 0 { Some(c.unknown_events as f64 / c.total_events as f64) } else { None },
        "wrap_events": c.wrap_events,
        "wrap_unknown_events": c.wrap_unknown_events,
        "wrap_unknown_ratio": if c.wrap_events > 0 { Some(c.wrap_unknown_events as f64 / c.wrap_events as f64) } else { None },
        "total_usd_display": c.total_usd_display,
        "tokens": {
            "input": c.tokens.input,
            "output": c.tokens.output,
            "cache_read": c.tokens.cache_read,
            "cache_write": c.tokens.cache_write,
        },
    })
}

fn timing_json(t: &dgate_core::stats::TimingStatsResult) -> Value {
    json!({
        "intervals_unavailable": t.intervals_unavailable,
        "coverage_ratio": t.coverage_ratio,
        "execution_ms": t.execution_ms,
        "sum_execution_ms": t.sum_execution_ms,
        "parallel_gain_ms": t.parallel_gain_ms,
        "wait_ms": t.wait_ms,
        "human_wait_ms": t.human_wait_ms,
        "wall_ms": t.wall_ms,
        "dropped": t.dropped,
        "forks_total": t.forks_total,
        "forks_with_intervals": t.forks_with_intervals,
        "intervals": t.intervals,
    })
}

pub fn cmd_stats(args: &ParsedArgs, json: bool) -> CmdResult {
    let want_cost = crate::args::bool_flag(args, "cost");
    let want_timing = crate::args::bool_flag(args, "timing");
    let want_savings = crate::args::bool_flag(args, "savings");
    let any_section = want_cost || want_timing || want_savings;
    let include_cost = want_cost || !any_section;
    let include_timing = want_timing || !any_section;
    let include_savings = want_savings;

    let sublead_wake_tokens: Option<i64> = match optional_flag(args, "sublead-wake-tokens") {
        None => None,
        Some(raw) => {
            let parsed = raw.parse::<i64>().map_err(|_| {
                DgError::Usage(UsageError(
                    "--sublead-wake-tokens must be a non-negative integer".to_string(),
                ))
            })?;
            if parsed < 0 {
                return Err(DgError::Usage(UsageError(
                    "--sublead-wake-tokens must be >= 0".to_string(),
                )));
            }
            Some(parsed)
        }
    };

    let days = parse_int_flag(args, "days", 14)?;
    let fork_id = optional_flag(args, "fork");
    let project_dir = optional_flag(args, "project");
    let project_id = project_dir
        .as_deref()
        .map(|d| resolve_identity(Some(d)).map(|i| i.project_id))
        .transpose()?;
    let db = open_reader(db_flag(args).as_deref())?;

    let cost = if include_cost {
        Some(compute_cost_stats(
            &db,
            &CostStatsOptions { project_id: project_id.clone(), days: Some(days), now_ms: None },
        ))
    } else {
        None
    };
    let timing = if include_timing {
        Some(compute_timing_stats(
            &db,
            &TimingStatsOptions {
                project_id: project_id.clone(),
                fork_id: fork_id.clone(),
                days: Some(days),
                now_ms: None,
            },
        ))
    } else {
        None
    };
    let savings = if include_savings {
        Some(compute_savings_stats(
            &db,
            &SavingsStatsOptions {
                project_id: project_id.clone(),
                project_dir: project_dir.as_deref().map(PathBuf::from),
                days: Some(days),
                now_ms: None,
                sublead_wake_tokens,
            },
        ))
    } else {
        None
    };

    let human = {
        let mut parts: Vec<String> = Vec::new();
        if let Some(c) = &cost {
            let usd = match c.total_usd_display {
                Some(v) => format!("${v:.4}"),
                None => "unavailable".to_string(),
            };
            let (u_num, u_den, u_label) = if c.wrap_events > 0 {
                (c.wrap_unknown_events, c.wrap_events, "wrap_unknown")
            } else {
                (c.unknown_events, c.total_events, "unknown")
            };
            let ratio = (u_den > 0).then(|| u_num as f64 / u_den as f64);
            let unknown = match ratio {
                Some(r) if r < 0.10 => format!("{u_num}/{u_den} ({:.1}%)", r * 100.0),
                Some(r) => format!("{u_num}/{u_den} ({:.1}%, goal <10% unmet)", r * 100.0),
                None => u_num.to_string(),
            };
            parts.push(format!(
                "cost events={} known_usd={usd} {u_label}={unknown} tokens(in/out/cr/cw)={}/{}/{}/{}{}",
                c.total_events,
                c.tokens.input,
                c.tokens.output,
                c.tokens.cache_read,
                c.tokens.cache_write,
                if c.schema_v1 { " (schema_v1)" } else { "" },
            ));
        }
        if let Some(t) = &timing {
            parts.push(if t.intervals_unavailable {
                "timing intervals_unavailable (v1 schema)".to_string()
            } else {
                format!(
                    "timing exec={:.0}ms wait={:.0}ms wall={:.0}ms coverage={:.3}",
                    t.execution_ms, t.wait_ms, t.wall_ms, t.coverage_ratio
                )
            });
        }
        if let Some(s) = &savings {
            let rem = s
                .removed_all_tokens
                .map(|v| format!("{v}tok"))
                .unwrap_or_else(|| "n/a".to_string());
            let net = s
                .net_saved_all_tokens
                .map(|v| format!("{v:+}tok"))
                .unwrap_or_else(|| "n/a".to_string());
            let ovh = s
                .overhead_token_ratio
                .map(|r| format!("{:.1}%", r * 100.0))
                .unwrap_or_else(|| "n/a".to_string());
            let mut line = format!(
                "savings verdict={} introduced={}tok removed={rem} net={net} overhead={ovh}",
                s.verdict.as_str(),
                s.introduced.total.tokens.all_tokens,
            );
            if !s.warnings.is_empty() {
                line.push_str(&format!(" warnings={}", s.warnings.len()));
            }
            parts.push(line);
        }
        format!("[stats] {}", parts.join(" · "))
    };
    let mut payload = Map::new();
    payload.insert("cmd".into(), json!("stats"));
    payload.insert("project_id".into(), json!(project_id));
    payload.insert("days".into(), json!(days));
    payload.insert("fork_id".into(), json!(fork_id));
    payload.insert("cost".into(), json!(cost.as_ref().map(cost_json)));
    payload.insert("timing".into(), json!(timing.as_ref().map(timing_json)));
    if let Some(s) = &savings {
        payload.insert(
            "savings".into(),
            serde_json::to_value(s).unwrap_or(Value::Null),
        );
    }
    emit(json, human, &Value::Object(payload));
    Ok(0)
}
