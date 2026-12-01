//! `dg record` — 표본 1건 기록(dg.ts cmdRecord 대응).
use serde_json::{json, Map, Value};

use crate::args::{optional_flag, parse_float_flag, parse_int_flag, require_flag, ParsedArgs};
use crate::util::prelude::*;
use dgate_core::engine::{self, EventSource, RecordInput};

pub fn parse_source(v: &str) -> Result<EventSource, DgError> {
    EventSource::parse(v).ok_or_else(|| {
        DgError::Usage(crate::args::UsageError(format!(
            "invalid --source \"{v}\" (allowed: hook|agy_stream|transcript|rest_api|cli|wrap|ttl_orphan|neon_backprop)"
        )))
    })
}

/// `--input-tokens/--output-tokens/--cache-read-tokens/--cache-write-tokens`(음이 아닌 정수)·
/// `--cost-usd`(≥0)·`--cost-status(reported|estimated)`. 토큰 없이 `--cost-status`만 주면
/// 거부한다(금액·상태만으로 unknown을 덮어쓰는 것을 막는다).
#[derive(Default)]
pub struct UsageFlags {
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cache_read_tokens: Option<i64>,
    pub cache_write_tokens: Option<i64>,
    pub cost_usd: Option<f64>,
    pub cost_status: Option<dgate_core::roster::CostStatus>,
}

pub fn parse_usage_flags(args: &ParsedArgs) -> Result<UsageFlags, DgError> {
    let nonneg_int = |name: &str| -> Result<Option<i64>, DgError> {
        match optional_flag(args, name) {
            None => Ok(None),
            Some(raw) => {
                let v = raw.trim().parse::<i64>().map_err(|_| {
                    DgError::Usage(crate::args::UsageError(format!("invalid --{name} \"{raw}\" (integer)")))
                })?;
                if v < 0 {
                    return Err(DgError::Usage(crate::args::UsageError(format!(
                        "invalid --{name} \"{raw}\" (must be >= 0)"
                    ))));
                }
                Ok(Some(v))
            }
        }
    };
    let mut f = UsageFlags {
        input_tokens: nonneg_int("input-tokens")?,
        output_tokens: nonneg_int("output-tokens")?,
        cache_read_tokens: nonneg_int("cache-read-tokens")?,
        cache_write_tokens: nonneg_int("cache-write-tokens")?,
        cost_usd: None,
        cost_status: None,
    };
    if let Some(raw) = optional_flag(args, "cost-usd") {
        let v = raw.trim().parse::<f64>().map_err(|_| {
            DgError::Usage(crate::args::UsageError(format!("invalid --cost-usd \"{raw}\" (number)")))
        })?;
        if !(v >= 0.0) {
            return Err(DgError::Usage(crate::args::UsageError(format!(
                "invalid --cost-usd \"{raw}\" (must be >= 0)"
            ))));
        }
        f.cost_usd = Some(v);
    }
    if let Some(raw) = optional_flag(args, "cost-status") {
        let status = match raw.trim() {
            "reported" => dgate_core::roster::CostStatus::Reported,
            "estimated" => dgate_core::roster::CostStatus::Estimated,
            other => {
                return Err(DgError::Usage(crate::args::UsageError(format!(
                    "invalid --cost-status \"{other}\" (allowed: reported|estimated)"
                ))))
            }
        };
        if f.input_tokens.is_none() && f.output_tokens.is_none() {
            return Err(DgError::Usage(crate::args::UsageError(
                "--cost-status requires --input-tokens or --output-tokens".into(),
            )));
        }
        f.cost_status = Some(status);
    } else if f.input_tokens.is_some() || f.output_tokens.is_some() {
        // 토큰만 준 경우 — 금액 유무와 무관하게 estimated(reported는 명시해야 한다)
        f.cost_status = Some(dgate_core::roster::CostStatus::Estimated);
    }
    Ok(f)
}

pub fn cmd_record(args: &ParsedArgs, json: bool) -> CmdResult {
    let route = parse_route(&require_flag(args, "route")?, "route")?;
    let tool_class = require_flag(args, "tool-class")?;
    let tool_name = require_flag(args, "tool")?;
    let ok_raw = require_flag(args, "ok")?;
    if ok_raw != "0" && ok_raw != "1" {
        return Err(DgError::Usage(crate::args::UsageError(format!(
            "invalid --ok \"{ok_raw}\" (allowed: 0|1)"
        ))));
    }
    let ok = ok_raw == "1";
    let weight = parse_float_flag(args, "weight", 1.0)?;
    let is_retry = crate::args::bool_flag(args, "is-retry");
    let conversation = optional_flag(args, "conversation");
    let source = parse_source(&optional_flag(args, "source").unwrap_or_else(|| "cli".into()))?;
    let target_hash = optional_flag(args, "target-hash");
    let error_snippet = optional_flag(args, "error");
    let step = if optional_flag(args, "step").is_some() {
        Some(parse_int_flag(args, "step", 0)?)
    } else {
        None
    };
    let command_line = optional_flag(args, "command");
    // 토큰·비용(선택) — 플래그가 있을 때만 채운다(없으면 unknown 유지)
    let tokens = parse_usage_flags(args)?;
    let dedupe_key = optional_flag(args, "dedupe");
    let fork_id = optional_flag(args, "fork");
    let identity = resolve_identity(optional_flag(args, "project").as_deref())?;
    let db = open_writer(db_flag(args).as_deref())?;
    engine::settle_orphans(&db, now_ms()).map_err(DgError::Fatal)?;
    let res = engine::record_tool_outcome(
        &db,
        &RecordInput {
            project_id: &identity.project_id,
            project_label: &identity.project_label,
            route,
            tool_class: &tool_class,
            tool_name: &tool_name,
            ok,
            weight: Some(weight),
            is_retry: Some(is_retry),
            conversation_id: conversation.as_deref(),
            step,
            target_hash: target_hash.as_deref(),
            error_snippet: error_snippet.as_deref(),
            source: Some(source),
            dedupe_key: dedupe_key.as_deref(),
            fork_id: fork_id.as_deref(),
            command_line: command_line.as_deref(),
            input_tokens: tokens.input_tokens,
            output_tokens: tokens.output_tokens,
            cache_read_tokens: tokens.cache_read_tokens,
            cache_write_tokens: tokens.cache_write_tokens,
            cost_usd: tokens.cost_usd,
            cost_status: tokens.cost_status,
            ..Default::default()
        },
    )
    .map_err(DgError::Fatal)?;

    let mut data = Map::new();
    data.insert("recorded".into(), json!(res.recorded));
    data.insert("reason".into(), json!(res.reason));
    data.insert("is_retry".into(), json!(res.is_retry));
    data.insert("route".into(), json!(res.route.as_str()));
    data.insert("p_after".into(), json!(res.p_after));
    data.insert("consecutive_errors".into(), json!(res.consecutive_errors));
    data.insert("session_consec_err".into(), json!(res.session_consec_err));
    if let Some(k) = &dedupe_key {
        data.insert("dedupe_key".into(), json!(k));
    }
    if let Some(status) = tokens.cost_status {
        data.insert(
            "cost".into(),
            json!({
                "input_tokens": tokens.input_tokens,
                "output_tokens": tokens.output_tokens,
                "cache_read_tokens": tokens.cache_read_tokens,
                "cache_write_tokens": tokens.cache_write_tokens,
                "cost_usd": tokens.cost_usd,
                "cost_status": status.as_str(),
            }),
        );
    }
    let human = format!(
        "[record] {}/{} ok={} → {}{} p_after={:.3}",
        route.as_str(),
        tool_class,
        if ok { 1 } else { 0 },
        if res.recorded {
            "recorded".to_string()
        } else {
            format!("skipped ({})", res.reason.unwrap_or(""))
        },
        if res.is_retry { " [retry]" } else { "" },
        res.p_after,
    );
    emit(json, human, &Value::Object(data));
    Ok(0)
}
