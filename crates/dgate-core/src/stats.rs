//! 비용 인심 동적 라우팅(θ_sharp)·비용 통계·구간 합집합 타이밍 통계 —
//! `src/decision/stats.ts` (PB-2A)의 Rust 포팅.
//!
//! 목적:
//! - B2: `θ_sharp = clamp((C_eff(explore)+C_switch)/(C_eff(lead)+C_switch), 0.70, 0.90)`
//!   — 상수 0.70 대신 탐색/리드 상대비용과 쿼터 희소도 승수(κ_quota)로 임계치를 산출한다.
//! - B2: `decision_events.cost_status` 집계 — 'unknown' 이벤트를 $0으로 위장 합산하지 않는다.
//! - B3: `fork_intervals`의 exec/wait/human 구간을 합집합으로 측정해 병렬 중복을 제거한다.
//!
//! 주의:
//! - v1 DB 호환: `cost_status` 컬럼/`fork_intervals` 테이블 부재 시 오류 없이 안전 반환한다.
//! - 읽기 전용 — `settle_orphans` 등 쓰기 경로를 절대 호출하지 않는다.
//! - `θ` 하한은 `SHARP_P_THRESHOLD`(0.70) — 어떤 비용 설정에서도 하향하지 않는다.

use std::collections::HashMap;

use rusqlite::Connection;

use crate::db::{has_column, has_table};
use crate::engine::SHARP_P_THRESHOLD;
use crate::roster::{effective_quota_bucket, RoleSlot, RoleWorkerSpec, RosterProfile};

// ---------- B2: 비용 인식 동적 sharp 임계치 (arch §3.2) ----------

/// θ_sharp 하한 — 현행 상수와 동일(0.70). 표본 정직성 보호를 위해 하향 금지
pub const SHARP_FLOOR: f64 = SHARP_P_THRESHOLD;
/// θ_sharp 상한 — 탐색이 리드보다 비싼 프로필의 실패 비용 폭등 방지
pub const SHARP_CEIL: f64 = 0.9;
/// 전환 오버헤드 상대비용 C_switch (arch §3.2)
pub const C_SWITCH_REL: f64 = 1.5;

/// `pricing.relativeCost` 미지정 시 슬롯 기본 상대비용 (1.0 = deepseek-flash 기준)
pub fn slot_default_relative_cost(slot: RoleSlot) -> f64 {
    match slot {
        RoleSlot::Lead => 5.0,
        RoleSlot::Explore => 1.0,
        RoleSlot::Coder => 3.0,
        RoleSlot::Verifier => 1.5,
        RoleSlot::Advisor => 8.0,
    }
}

/// 슬롯의 유효 상대비용 — 명시 `pricing.relativeCost`(유효 숫자·비음수) 우선, 아니면 슬롯 기본값
fn relative_cost_of(slot: RoleSlot, spec: Option<&RoleWorkerSpec>) -> f64 {
    if let Some(rel) = spec.and_then(|s| s.pricing.as_ref()).and_then(|p| p.relative_cost) {
        if rel.is_finite() && rel >= 0.0 {
            return rel;
        }
    }
    slot_default_relative_cost(slot)
}

/// 쿼터 희소도 승수 κ_quota(b) = 1 + 4·max(0, turnsUsed/budget − 0.5)².
/// 예산 미정의·0 이하이면 1.0(중립). 50% 이하 → 1.0, 100% → 2.0.
pub fn compute_quota_multiplier(turns_used: f64, daily_budget: f64) -> f64 {
    if !(daily_budget > 0.0) {
        return 1.0;
    }
    let over = turns_used / daily_budget - 0.5;
    1.0 + 4.0 * f64::max(0.0, over).powi(2)
}

/// [`crate::engine::compute_dynamic_sharp_threshold`] 입력 — 버킷 사용량은 미지정 버킷이 사용량 0(κ=1.0)이다.
pub struct DynamicSharpThresholdInput<'a> {
    pub profile: &'a RosterProfile,
    /// 버킷별 오늘 사용 턴 수 (예: `{ agy: 15 }`). 미지정 버킷은 사용량 0 → κ=1.0
    pub bucket_usage: Option<&'a HashMap<String, i64>>,
    /// 전환 오버헤드 — 기본 C_SWITCH_REL = 1.5
    pub switch_cost: Option<f64>,
    /// 하한 — 기본 SHARP_FLOOR = 0.70
    pub floor: Option<f64>,
    /// 상한 — 기본 SHARP_CEIL = 0.90
    pub ceil: Option<f64>,
}

/// 동적 sharp 임계치 산출 결과 — 비용 구성 요소까지 그대로 노출해 감사 가능성을 유지한다.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DynamicSharpThresholdResult {
    /// clamp((exploreCost + switch) / (leadCost + switch), floor, ceil)
    pub threshold: f64,
    /// κ 반영 후 탐색 슬롯 유효 비용 C_eff(explore)
    pub explore_cost: f64,
    /// κ 반영 후 리드 슬롯 유효 비용 C_eff(lead)
    pub lead_cost: f64,
    pub explore_multiplier: f64,
    pub lead_multiplier: f64,
}

/// 슬롯의 (스펙, κ_quota) 쌍 — 버킷 사용량/예산이 모두 알려져야 승수가 움직인다.
fn slot_multiplier<'a>(
    profile: &'a RosterProfile,
    usage: &HashMap<String, i64>,
    slot: RoleSlot,
) -> (Option<&'a RoleWorkerSpec>, f64) {
    let spec = profile.roles.get(&slot);
    let bucket = spec.and_then(effective_quota_bucket);
    let used = bucket.as_ref().map(|b| usage.get(b).copied().unwrap_or(0)).unwrap_or(0);
    let budget = profile
        .daily_turn_budgets
        .as_ref()
        .and_then(|b| bucket.as_ref().and_then(|bk| b.get(bk).copied()))
        .unwrap_or(0);
    (spec, compute_quota_multiplier(used as f64, budget as f64))
}

/// 프로필 기반 동적 sharp 임계치 (arch §3.2).
/// 기본 `quota-saver`(explore=1.0, lead=5.0, switch=1.5) → 2.5/6.5 = 0.3846 → 0.70
/// (기존 상수와 정확히 일치). `C_eff(lead)+switch <= 0`이면 보수 최대 ceil 반환.
pub fn compute_dynamic_sharp_threshold(input: &DynamicSharpThresholdInput) -> DynamicSharpThresholdResult {
    let switch_cost = input.switch_cost.unwrap_or(C_SWITCH_REL);
    let floor = input.floor.unwrap_or(SHARP_FLOOR);
    let ceil = input.ceil.unwrap_or(SHARP_CEIL);
    let empty: HashMap<String, i64> = HashMap::new();
    let usage = input.bucket_usage.unwrap_or(&empty);

    let (ex_spec, ex_m) = slot_multiplier(input.profile, usage, RoleSlot::Explore);
    let (ld_spec, ld_m) = slot_multiplier(input.profile, usage, RoleSlot::Lead);
    let explore_cost = relative_cost_of(RoleSlot::Explore, ex_spec) * ex_m;
    let lead_cost = relative_cost_of(RoleSlot::Lead, ld_spec) * ld_m;
    let denom = lead_cost + switch_cost;
    // 분모 0 방어: 비용 정보가 붕괴한 경우 보수 최대치로 고정
    let ratio = if denom > 0.0 { (explore_cost + switch_cost) / denom } else { f64::INFINITY };
    DynamicSharpThresholdResult {
        threshold: ratio.clamp(floor, ceil),
        explore_cost,
        lead_cost,
        explore_multiplier: ex_m,
        lead_multiplier: ld_m,
    }
}

// ---------- B2: 비용 통계 (decision_events cost_status 집계) ----------

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CostStatsOptions {
    pub project_id: Option<String>,
    pub days: Option<i64>,
    pub now_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CostStatusBucket {
    pub events: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub usd: f64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CostByStatus {
    pub reported: i64,
    pub estimated: i64,
    pub unknown: i64,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CostPerStatus {
    pub reported: CostStatusBucket,
    pub estimated: CostStatusBucket,
    pub unknown: CostStatusBucket,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct CostTokensSummary {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct CostStatsResult {
    /// v1 DB(cost_status 컬럼 부재) — 집계 불가를 명시한다
    pub schema_v1: bool,
    pub total_events: i64,
    /// cost_status별 이벤트 건수
    pub by_status: CostByStatus,
    /// cost_status별 건수·토큰·금액 상세
    pub per_status: CostPerStatus,
    pub reported_usd: f64,
    pub estimated_usd: f64,
    /// reported + estimated — 실제 알려진 금액만의 합
    pub known_usd: f64,
    pub unknown_events: i64,
    /// 토큰(>0)은 수집됐지만 단가 부재로 `cost_usd IS NULL`인 행 수 — C-1 정직성 가드 대상.
    pub unpriced_token_events: i64,
    /// 워커 실행(`source='wrap'`) 단위 집계 — per-tool `hook` 이벤트를 분리해 실제 비용 수집률을 판정
    pub wrap_events: i64,
    pub wrap_unknown_events: i64,
    /// 불변식 C-1: unknown_events > 0 또는 unpriced_token_events > 0이면 반드시 None ($0 위장 합산 금지)
    pub total_usd_display: Option<f64>,
    pub tokens: CostTokensSummary,
}

impl Default for CostStatsResult {
    fn default() -> Self {
        CostStatsResult {
            schema_v1: true,
            total_events: 0,
            by_status: CostByStatus::default(),
            per_status: CostPerStatus::default(),
            reported_usd: 0.0,
            estimated_usd: 0.0,
            known_usd: 0.0,
            unknown_events: 0,
            unpriced_token_events: 0,
            wrap_events: 0,
            wrap_unknown_events: 0,
            total_usd_display: None,
            tokens: CostTokensSummary::default(),
        }
    }
}

fn now_ms_of(opt: Option<i64>) -> i64 {
    opt.unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis() as i64)
            .unwrap_or(0)
    })
}

/// `decision_events` 비용 집계 (읽기 전용).
/// v1 DB(cost_status 부재)는 전 건을 unknown으로 안전 반환한다.
pub fn compute_cost_stats(db: &Connection, opts: &CostStatsOptions) -> CostStatsResult {
    let now_ms = now_ms_of(opts.now_ms);
    let since_ms: Option<i64> = opts.days.map(|d| now_ms - d * 86_400_000);

    let mut where_clauses: Vec<&str> = Vec::new();
    let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(pid) = &opts.project_id {
        where_clauses.push("project_id = ?");
        params.push(Box::new(pid.clone()));
    }
    if let Some(since) = since_ms {
        where_clauses.push("created_at_ms >= ?");
        params.push(Box::new(since));
    }
    let where_sql = if where_clauses.is_empty() {
        String::new()
    } else {
        format!(" WHERE {}", where_clauses.join(" AND "))
    };

    let mut base = CostStatsResult::default();
    if !has_table(db, "decision_events") {
        return base;
    }

    if !has_column(db, "decision_events", "cost_status") {
        // v1 안전 반환 — 비용 메타가 없으므로 전 건을 unknown으로 보고한다
        let sql = format!("SELECT COUNT(*) AS n FROM decision_events{}", where_sql);
        let n: i64 = db
            .query_row(
                sql.as_str(),
                rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())),
                |r| r.get(0),
            )
            .unwrap_or(0);
        base.total_events = n;
        base.unknown_events = n;
        base.by_status.unknown = n;
        base.per_status.unknown.events = n;
        return base;
    }

    let sql = format!(
        "SELECT cost_status AS st, source AS src, COUNT(*) AS n,
                COALESCE(SUM(input_tokens), 0)       AS ti,
                COALESCE(SUM(output_tokens), 0)      AS to_,
                COALESCE(SUM(cache_read_tokens), 0)  AS tcr,
                COALESCE(SUM(cache_write_tokens), 0) AS tcw,
                COALESCE(SUM(cost_usd), 0)           AS usd,
                COALESCE(SUM(CASE WHEN cost_usd IS NULL
                                   AND (COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0)
                                        + COALESCE(cache_read_tokens, 0) + COALESCE(cache_write_tokens, 0)) > 0
                                  THEN 1 ELSE 0 END), 0) AS unpriced
           FROM decision_events{}
          GROUP BY cost_status, source",
        where_sql
    );
    let rows: Vec<(String, String, i64, i64, i64, i64, i64, f64, i64)> = match db.prepare(sql.as_str()) {
        Ok(mut stmt) => stmt
            .query_map(rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())), |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, i64>(3)?,
                    r.get::<_, i64>(4)?,
                    r.get::<_, i64>(5)?,
                    r.get::<_, i64>(6)?,
                    r.get::<_, f64>(7)?,
                    r.get::<_, i64>(8)?,
                ))
            })
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };

    let mut total = 0;
    for (st, src, n, ti, to_, tcr, tcw, usd, unpriced) in rows {
        let bucket = match st.as_str() {
            "reported" => &mut base.per_status.reported,
            "estimated" => &mut base.per_status.estimated,
            _ => &mut base.per_status.unknown,
        };
        bucket.events += n;
        bucket.input_tokens += ti;
        bucket.output_tokens += to_;
        bucket.cache_read_tokens += tcr;
        bucket.cache_write_tokens += tcw;
        bucket.usd += usd;
        total += n;
        base.unpriced_token_events += unpriced;
        if src == "wrap" {
            base.wrap_events += n;
            if st != "reported" && st != "estimated" {
                base.wrap_unknown_events += n;
            }
        }
        match st.as_str() {
            "reported" => base.reported_usd += usd,
            "estimated" => base.estimated_usd += usd,
            _ => base.unknown_events += n,
        }
    }
    base.schema_v1 = false;
    base.total_events = total;
    base.by_status = CostByStatus {
        reported: base.per_status.reported.events,
        estimated: base.per_status.estimated.events,
        unknown: base.per_status.unknown.events,
    };
    base.known_usd = base.reported_usd + base.estimated_usd;
    base.tokens = CostTokensSummary {
        input: base.per_status.reported.input_tokens
            + base.per_status.estimated.input_tokens
            + base.per_status.unknown.input_tokens,
        output: base.per_status.reported.output_tokens
            + base.per_status.estimated.output_tokens
            + base.per_status.unknown.output_tokens,
        cache_read: base.per_status.reported.cache_read_tokens
            + base.per_status.estimated.cache_read_tokens
            + base.per_status.unknown.cache_read_tokens,
        cache_write: base.per_status.reported.cache_write_tokens
            + base.per_status.estimated.cache_write_tokens
            + base.per_status.unknown.cache_write_tokens,
    };
    // 불변식 C-1: unknown 또는 토큰이 있는데 미가격(cost_usd IS NULL)인 행이 1건이라도 있으면 총액 표시 거부
    base.total_usd_display = if base.unknown_events > 0 || base.unpriced_token_events > 0 {
        None
    } else {
        Some(base.known_usd)
    };
    base
}

// ---------- B3: 구간 합집합 타이밍 통계 (fork_intervals) ----------

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnionInterval {
    pub start: f64,
    pub end: f64,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UnionResult {
    /// 겹침·인접 병합 후 실측 길이 합 (ms)
    pub union_ms: f64,
    /// 병합 없는 단순 합 (ms) — 병렬 처리량 지표
    pub sum_ms: f64,
    /// 유효하지 않아 버린 구간 수 (end < start, 비유한 값)
    pub dropped: usize,
}

/// 구간 합집합 길이 측정 — 시작 시각 정렬 후 겹치거나 인접한(s <= curE) 구간을 병합한다.
/// 인접 병합([0,100]+[100,200] → 200)이 빈틈을 만들지 않는다.
pub fn union_intervals_ms(intervals: &[UnionInterval]) -> UnionResult {
    let mut segs: Vec<(f64, f64)> = Vec::new();
    let mut dropped: usize = 0;
    let mut sum_ms = 0.0;
    for it in intervals {
        let (s, e) = (it.start, it.end);
        if !s.is_finite() || !e.is_finite() || e < s {
            dropped += 1;
            continue;
        }
        segs.push((s, e));
        sum_ms += e - s;
    }
    segs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut union_ms = 0.0;
    let mut cur: Option<(f64, f64)> = None;
    for &(s, e) in &segs {
        match cur {
            None => cur = Some((s, e)),
            Some((cs, mut ce)) => {
                if s <= ce {
                    if e > ce {
                        ce = e;
                    }
                    cur = Some((cs, ce));
                } else {
                    union_ms += ce - cs;
                    cur = Some((s, e));
                }
            }
        }
    }
    if let Some((cs, ce)) = cur {
        union_ms += ce - cs;
    }
    UnionResult { union_ms, sum_ms, dropped }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct TimingStatsOptions {
    pub project_id: Option<String>,
    pub fork_id: Option<String>,
    pub days: Option<i64>,
    pub now_ms: Option<i64>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct TimingStatsResult {
    /// v1 DB(fork_intervals 테이블 부재) — 구간 데이터 없음을 명시한다
    pub intervals_unavailable: bool,
    /// 구간 보유 fork / 전체 fork
    pub coverage_ratio: f64,
    /// exec 구간 합집합 — 병렬 중복 제거된 실제 실행 시간
    pub execution_ms: f64,
    /// exec 단순 합 — 병렬 포함 처리량
    pub sum_execution_ms: f64,
    /// max(0, sum_execution_ms - execution_ms) — 병렬화로 절약한 시간
    pub parallel_gain_ms: f64,
    /// wait 구간 합집합 — 발행~실행 개시·종료~종결 대기
    pub wait_ms: f64,
    /// human 구간 합집합 — 사람 승인/파킹
    pub human_wait_ms: f64,
    /// 전체 구간 최소 start ~ 최대 end
    pub wall_ms: f64,
    /// 버린 비정상 구간 수
    pub dropped: usize,
    pub forks_total: i64,
    pub forks_with_intervals: usize,
    pub intervals: usize,
}

impl Default for TimingStatsResult {
    fn default() -> Self {
        TimingStatsResult {
            intervals_unavailable: true,
            coverage_ratio: 0.0,
            execution_ms: 0.0,
            sum_execution_ms: 0.0,
            parallel_gain_ms: 0.0,
            wait_ms: 0.0,
            human_wait_ms: 0.0,
            wall_ms: 0.0,
            dropped: 0,
            forks_total: 0,
            forks_with_intervals: 0,
            intervals: 0,
        }
    }
}

/// `fork_intervals` 기반 실행/대기 통계 (읽기 전용).
/// v1 DB(테이블 부재)는 `intervals_unavailable: true` + 전부 0으로 안전 반환한다.
/// 열린 구간(end NULL)은 now_ms로 절단해 미래로 새어 나가지 않게 한다.
pub fn compute_timing_stats(db: &Connection, opts: &TimingStatsOptions) -> TimingStatsResult {
    if !has_table(db, "fork_intervals") || !has_table(db, "forks") {
        return TimingStatsResult::default();
    }

    let now_ms = now_ms_of(opts.now_ms);
    let since_ms: Option<i64> = opts.days.map(|d| now_ms - d * 86_400_000);

    // fork 스코프 총수 (coverage 분모)
    let mut fork_where: Vec<&str> = Vec::new();
    let mut fork_params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(fid) = &opts.fork_id {
        fork_where.push("fork_id = ?");
        fork_params.push(Box::new(fid.clone()));
    }
    if let Some(pid) = &opts.project_id {
        fork_where.push("project_id = ?");
        fork_params.push(Box::new(pid.clone()));
    }
    if let Some(since) = since_ms {
        fork_where.push("created_at_ms >= ?");
        fork_params.push(Box::new(since));
    }
    let fork_sql = format!(
        "SELECT COUNT(*) AS n FROM forks{}",
        if fork_where.is_empty() {
            String::new()
        } else {
            format!(" WHERE {}", fork_where.join(" AND "))
        }
    );
    let forks_total: i64 = db
        .query_row(
            fork_sql.as_str(),
            rusqlite::params_from_iter(fork_params.iter().map(|p| p.as_ref())),
            |r| r.get(0),
        )
        .unwrap_or(0);

    // 구간 수집: fork 스코프에 JOIN, 윈도 겹침(end >= since 또는 미종결)만
    let mut iv_where: Vec<&str> = Vec::new();
    let mut iv_params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(fid) = &opts.fork_id {
        iv_where.push("fi.fork_id = ?");
        iv_params.push(Box::new(fid.clone()));
    }
    if let Some(pid) = &opts.project_id {
        iv_where.push("f.project_id = ?");
        iv_params.push(Box::new(pid.clone()));
    }
    if let Some(since) = since_ms {
        iv_where.push("(fi.ended_at_ms IS NULL OR fi.ended_at_ms >= ?)");
        iv_params.push(Box::new(since));
    }
    let iv_sql = format!(
        "SELECT fi.fork_id, fi.phase, fi.started_at_ms, fi.ended_at_ms
           FROM fork_intervals fi JOIN forks f ON f.fork_id = fi.fork_id
          {}",
        if iv_where.is_empty() {
            String::new()
        } else {
            format!("WHERE {}", iv_where.join(" AND "))
        }
    );
    let rows: Vec<(String, String, i64, Option<i64>)> = match db.prepare(iv_sql.as_str()) {
        Ok(mut stmt) => stmt
            .query_map(rusqlite::params_from_iter(iv_params.iter().map(|p| p.as_ref())), |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };

    // 윈도 클램프 + phase별 구간 분류
    let clip_lo = since_ms.map(|v| v as f64).unwrap_or(f64::NEG_INFINITY);
    let clip_hi = now_ms as f64;
    let mut by_phase: (Vec<UnionInterval>, Vec<UnionInterval>, Vec<UnionInterval>) =
        (Vec::new(), Vec::new(), Vec::new());
    let mut covered_forks: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut dropped: usize = 0;
    for (fork_id, phase, started, ended) in &rows {
        let s = f64::max(*started as f64, clip_lo);
        let e = f64::min(ended.unwrap_or(now_ms) as f64, clip_hi);
        if e < s {
            dropped += 1;
            continue;
        }
        let iv = UnionInterval { start: s, end: e };
        match phase.as_str() {
            "exec" => by_phase.0.push(iv),
            "human" => by_phase.2.push(iv),
            // 'wait' 및 미상 phase는 wait 버킷 — TS와 동일한 폴백
            _ => by_phase.1.push(iv),
        }
        covered_forks.insert(fork_id.clone());
    }

    let exec_res = union_intervals_ms(&by_phase.0);
    let wait_res = union_intervals_ms(&by_phase.1);
    let human_res = union_intervals_ms(&by_phase.2);

    let mut wall_ms = 0.0;
    let all_segs = by_phase
        .0
        .iter()
        .chain(by_phase.1.iter())
        .chain(by_phase.2.iter());
    let mut min_s = f64::INFINITY;
    let mut max_e = f64::NEG_INFINITY;
    let mut any = false;
    for seg in all_segs {
        any = true;
        if seg.start < min_s {
            min_s = seg.start;
        }
        if seg.end > max_e {
            max_e = seg.end;
        }
    }
    if any {
        wall_ms = max_e - min_s;
    }

    TimingStatsResult {
        intervals_unavailable: false,
        coverage_ratio: if forks_total > 0 {
            covered_forks.len() as f64 / forks_total as f64
        } else {
            0.0
        },
        execution_ms: exec_res.union_ms,
        sum_execution_ms: exec_res.sum_ms,
        parallel_gain_ms: f64::max(0.0, exec_res.sum_ms - exec_res.union_ms),
        wait_ms: wait_res.union_ms,
        human_wait_ms: human_res.union_ms,
        wall_ms,
        dropped: dropped + exec_res.dropped + wait_res.dropped + human_res.dropped,
        forks_total,
        forks_with_intervals: covered_forks.len(),
        intervals: rows.len(),
    }
}

/// 하단 복귀 카드(`다시 Lead · 리드`)용 실측 검증 요약 카운터(읽기전용).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ForkOutcomeCounts {
    /// 1차 PASS(`status='ok'` AND `rework_count=0`).
    pub pass: i64,
    /// 재작업 포함(`rework_count>0`).
    pub rework: i64,
    /// 실패·유기(`status IN ('fail','abandoned')`).
    pub fail: i64,
    /// 사람 대기/에스컬레이션(`status='waiting_human'`).
    pub waiting_human: i64,
}

impl ForkOutcomeCounts {
    pub fn total(&self) -> i64 {
        self.pass + self.rework + self.fail + self.waiting_human
    }
}

/// `forks` 테이블에서 검증 결과 집계를 읽는다(읽기전용 — 오류·테이블 부재 시 0 반환).
/// 실제 스키마 컬럼(`status`, `attempt`, `neon_verdict`)을 기준으로 집계한다.
pub fn fetch_fork_outcome_counts(conn: &Connection, project_id: Option<&str>) -> ForkOutcomeCounts {
    let sql = if project_id.is_some() {
        "SELECT \
            COALESCE(SUM(CASE WHEN status = 'ok' AND COALESCE(attempt, 1) <= 1 AND COALESCE(neon_verdict, '') != 'rework' THEN 1 ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN COALESCE(neon_verdict, '') = 'rework' OR (status = 'ok' AND COALESCE(attempt, 1) > 1) THEN 1 ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN status IN ('fail', 'abandoned') THEN 1 ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN status = 'waiting_human' THEN 1 ELSE 0 END), 0) \
         FROM forks WHERE project_id = ?1"
    } else {
        "SELECT \
            COALESCE(SUM(CASE WHEN status = 'ok' AND COALESCE(attempt, 1) <= 1 AND COALESCE(neon_verdict, '') != 'rework' THEN 1 ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN COALESCE(neon_verdict, '') = 'rework' OR (status = 'ok' AND COALESCE(attempt, 1) > 1) THEN 1 ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN status IN ('fail', 'abandoned') THEN 1 ELSE 0 END), 0), \
            COALESCE(SUM(CASE WHEN status = 'waiting_human' THEN 1 ELSE 0 END), 0) \
         FROM forks"
    };
    let res = if let Some(pid) = project_id {
        conn.query_row(sql, [pid], |r| {
            Ok(ForkOutcomeCounts {
                pass: r.get(0)?,
                rework: r.get(1)?,
                fail: r.get(2)?,
                waiting_human: r.get(3)?,
            })
        })
    } else {
        conn.query_row(sql, [], |r| {
            Ok(ForkOutcomeCounts {
                pass: r.get(0)?,
                rework: r.get(1)?,
                fail: r.get(2)?,
                waiting_human: r.get(3)?,
            })
        })
    };
    res.unwrap_or_default()
}

// ---------- Phase 1: Substitution Paradox 순절감 토큰 회계 (`dg stats --savings`) ----------

/// 기준선(baseline) 코호트 최소 실측 표본 수 — 미만이면 추정치 꾸며내지 않고 `InsufficientData`.
pub const MIN_BASELINE_SAMPLES: usize = 5;
/// `source='wrap'` 이벤트 중 토큰 미수집(`unknown`) 허용 상한 비율(10%).
pub const MAX_WRAP_UNKNOWN_RATIO: f64 = 0.10;
/// `source='wrap'` 이벤트 중 `role` 귀속률 하한(80%).
pub const MIN_ROLE_ATTRIBUTION_RATIO: f64 = 0.80;
/// 손익분기(`BreakEven`) 허용 상대 오차 대역(±5%).
pub const BREAKEVEN_BAND: f64 = 0.05;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SavingsStatsOptions {
    pub project_id: Option<String>,
    /// 선택적 프로젝트 디렉터리 — 제공 시 `<project_dir>/.herdr/pipelines/*.json`을 읽기전용 스캔한다.
    pub project_dir: Option<std::path::PathBuf>,
    pub days: Option<i64>,
    pub now_ms: Option<i64>,
    /// `--sublead-wake-tokens <N>` 명시 오버라이드(실측 `role='sublead'` 표본 < 5일 때만 사용).
    pub sublead_wake_tokens: Option<i64>,
}

/// 완전 토큰 회계(HarnessMinusMinus §4.4 — 캐시 토큰도 제외하지 않고 all/uncached 동시 보고).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TokenBreakdown {
    pub input: i64,
    pub output: i64,
    pub cache_read: i64,
    pub cache_write: i64,
    /// `input + output + cache_read + cache_write`
    pub all_tokens: i64,
    /// `input + output`
    pub uncached_tokens: i64,
}

impl TokenBreakdown {
    fn add(&mut self, input: i64, output: i64, cache_read: i64, cache_write: i64) {
        let i = input.max(0);
        let o = output.max(0);
        let cr = cache_read.max(0);
        let cw = cache_write.max(0);
        self.input += i;
        self.output += o;
        self.cache_read += cr;
        self.cache_write += cw;
        self.all_tokens += i + o + cr + cw;
        self.uncached_tokens += i + o;
    }

    fn add_other(&mut self, other: &TokenBreakdown) {
        self.input += other.input;
        self.output += other.output;
        self.cache_read += other.cache_read;
        self.cache_write += other.cache_write;
        self.all_tokens += other.all_tokens;
        self.uncached_tokens += other.uncached_tokens;
    }
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct CostBucket {
    pub events: i64,
    pub tokens: TokenBreakdown,
    pub known_usd: f64,
    /// 불변식 C-1: `unpriced_or_unknown_events == 0`일 때만 `Some(known_usd)`.
    pub usd: Option<f64>,
    pub unpriced_or_unknown_events: i64,
}

impl CostBucket {
    fn add_event(
        &mut self,
        input: i64,
        output: i64,
        cache_read: i64,
        cache_write: i64,
        cost_usd: Option<f64>,
        unpriced_or_unknown: bool,
    ) {
        self.events += 1;
        self.tokens.add(input, output, cache_read, cache_write);
        if let Some(u) = cost_usd {
            if u.is_finite() && u >= 0.0 {
                self.known_usd += u;
            }
        }
        if unpriced_or_unknown {
            self.unpriced_or_unknown_events += 1;
        }
        self.refresh_usd();
    }

    fn merge(&mut self, other: &CostBucket) {
        self.events += other.events;
        self.tokens.add_other(&other.tokens);
        self.known_usd += other.known_usd;
        self.unpriced_or_unknown_events += other.unpriced_or_unknown_events;
        self.refresh_usd();
    }

    fn refresh_usd(&mut self) {
        self.usd = if self.unpriced_or_unknown_events > 0 {
            None
        } else {
            Some((self.known_usd * 1e8).round() / 1e8)
        };
    }
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct DecisionApiCostSummary {
    pub total_calls: i64,
    pub shadow_calls: i64,
    pub on_calls: i64,
    pub shadow_tokens: TokenBreakdown,
    pub on_tokens: TokenBreakdown,
    pub total_tokens: TokenBreakdown,
    pub shadow_usd: f64,
    pub on_usd: f64,
    pub total_usd: f64,
}

/// `C_introduced` — 하네스가 추가한 직접 비용(100% 실측, 상호배타 6버킷).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct IntroducedBreakdown {
    pub decision_api: DecisionApiCostSummary,
    pub explore_workers: CostBucket,
    pub verification_gates: CostBucket,
    pub rework_and_retry: CostBucket,
    pub failed_or_rerouted_waste: CostBucket,
    pub unattributed_wrap: CostBucket,
    /// 위 6개 버킷의 상호배타 합계.
    pub total: CostBucket,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BaselineBasis {
    MeasuredLocal,
    MeasuredGlobal,
    UserOverride,
    InsufficientData,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct BaselineEstimate {
    pub basis: BaselineBasis,
    pub sample_count: usize,
    pub median_all_tokens: Option<f64>,
    pub iqr_all_tokens: Option<f64>,
    pub median_uncached_tokens: Option<f64>,
    pub median_usd: Option<f64>,
    pub cohort_label: String,
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct RemovedLeverResult {
    pub lever: String,
    /// 사실치 이벤트 건수(기준선 부족 시에도 항상 노출).
    pub event_count: i64,
    pub baseline: BaselineEstimate,
    pub estimated_all_tokens: Option<i64>,
    pub estimated_uncached_tokens: Option<i64>,
    pub estimated_usd: Option<f64>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ParadoxVerdict {
    NetPositive,
    BreakEven,
    NetNegative,
    InsufficientData,
}

impl ParadoxVerdict {
    pub fn as_str(&self) -> &'static str {
        match self {
            ParadoxVerdict::NetPositive => "net_positive",
            ParadoxVerdict::BreakEven => "break_even",
            ParadoxVerdict::NetNegative => "net_negative",
            ParadoxVerdict::InsufficientData => "insufficient_data",
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SavingsStatsResult {
    pub schema_v1: bool,
    pub introduced: IntroducedBreakdown,
    pub productive_coder: CostBucket,
    /// 사실적 오버헤드 비율 `C_introduced / (productive_coder + C_introduced)` (all_tokens 기준).
    /// 코호트 부족(`InsufficientData`) 시에도 분모 > 0이면 항상 계산한다.
    pub overhead_token_ratio: Option<f64>,
    pub levers: Vec<RemovedLeverResult>,
    pub removed_all_tokens: Option<i64>,
    pub removed_uncached_tokens: Option<i64>,
    pub removed_usd: Option<f64>,
    pub net_saved_all_tokens: Option<i64>,
    pub net_saved_uncached_tokens: Option<i64>,
    pub net_saved_usd: Option<f64>,
    pub verdict: ParadoxVerdict,
    pub wrap_events: i64,
    pub wrap_unknown_events: i64,
    pub wrap_unknown_ratio: Option<f64>,
    pub role_attributed_events: i64,
    pub role_attribution_ratio: Option<f64>,
    pub warnings: Vec<String>,
}

impl Default for SavingsStatsResult {
    fn default() -> Self {
        SavingsStatsResult {
            schema_v1: true,
            introduced: IntroducedBreakdown::default(),
            productive_coder: CostBucket::default(),
            overhead_token_ratio: None,
            levers: Vec::new(),
            removed_all_tokens: None,
            removed_uncached_tokens: None,
            removed_usd: None,
            net_saved_all_tokens: None,
            net_saved_uncached_tokens: None,
            net_saved_usd: None,
            verdict: ParadoxVerdict::InsufficientData,
            wrap_events: 0,
            wrap_unknown_events: 0,
            wrap_unknown_ratio: None,
            role_attributed_events: 0,
            role_attribution_ratio: None,
            warnings: Vec::new(),
        }
    }
}

#[derive(Debug, Clone)]
struct BaselineSample {
    all_tokens: f64,
    uncached_tokens: f64,
    usd: Option<f64>,
    forced_split: bool,
}

fn percentile_sorted(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    if sorted.len() == 1 {
        return sorted[0];
    }
    let idx = p.clamp(0.0, 1.0) * (sorted.len() - 1) as f64;
    let lo = idx.floor() as usize;
    let hi = idx.ceil() as usize;
    if lo == hi {
        sorted[lo]
    } else {
        let frac = idx - lo as f64;
        sorted[lo] + frac * (sorted[hi] - sorted[lo])
    }
}

fn median_and_iqr(values: &[f64]) -> Option<(f64, f64)> {
    let mut sorted: Vec<f64> = values.iter().copied().filter(|v| v.is_finite()).collect();
    if sorted.is_empty() {
        return None;
    }
    sorted.sort_by(|a, b| a.total_cmp(b));
    let med = percentile_sorted(&sorted, 0.5);
    let q25 = percentile_sorted(&sorted, 0.25);
    let q75 = percentile_sorted(&sorted, 0.75);
    Some((med, (q75 - q25).max(0.0)))
}

fn build_baseline_estimate(
    local: &[BaselineSample],
    global: &[BaselineSample],
    has_project_filter: bool,
    local_label: &str,
    global_label: &str,
) -> (BaselineEstimate, f64) {
    let (chosen, basis, label) = if has_project_filter && local.len() >= MIN_BASELINE_SAMPLES {
        (local, BaselineBasis::MeasuredLocal, local_label.to_string())
    } else if global.len() >= MIN_BASELINE_SAMPLES {
        (global, BaselineBasis::MeasuredGlobal, global_label.to_string())
    } else {
        let sample_count = if has_project_filter {
            local.len().max(global.len())
        } else {
            global.len()
        };
        return (
            BaselineEstimate {
                basis: BaselineBasis::InsufficientData,
                sample_count,
                median_all_tokens: None,
                iqr_all_tokens: None,
                median_uncached_tokens: None,
                median_usd: None,
                cohort_label: if has_project_filter {
                    local_label.to_string()
                } else {
                    global_label.to_string()
                },
            },
            0.0,
        );
    };

    let all_vals: Vec<f64> = chosen.iter().map(|s| s.all_tokens).collect();
    let uncached_vals: Vec<f64> = chosen.iter().map(|s| s.uncached_tokens).collect();
    let (med_all, iqr_all) = median_and_iqr(&all_vals).unwrap_or((0.0, 0.0));
    let med_uncached = median_and_iqr(&uncached_vals).map(|(m, _)| m);
    let all_priced = chosen.iter().all(|s| s.usd.is_some());
    let med_usd = if all_priced {
        let usds: Vec<f64> = chosen.iter().filter_map(|s| s.usd).collect();
        median_and_iqr(&usds).map(|(m, _)| (m * 1e8).round() / 1e8)
    } else {
        None
    };
    let forced_ratio = chosen.iter().filter(|s| s.forced_split).count() as f64 / chosen.len() as f64;
    (
        BaselineEstimate {
            basis,
            sample_count: chosen.len(),
            median_all_tokens: Some(med_all),
            iqr_all_tokens: Some(iqr_all),
            median_uncached_tokens: med_uncached,
            median_usd: med_usd,
            cohort_label: label,
        },
        forced_ratio,
    )
}

fn parse_meta_obj(raw: Option<&str>) -> serde_json::Map<String, serde_json::Value> {
    raw.and_then(|s| serde_json::from_str::<serde_json::Value>(s).ok())
        .and_then(|v| v.as_object().cloned())
        .unwrap_or_default()
}

fn meta_nonempty_str<'a>(
    meta: &'a serde_json::Map<String, serde_json::Value>,
    key: &str,
) -> Option<&'a str> {
    meta.get(key)
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// 라벨 꼬리 `-a<N>`에서 파이프라인 시도 번호 파싱(예: `coder-fk_1-a1` → `Some(1)`).
fn parse_label_attempt(label: Option<&str>) -> Option<u32> {
    let s = label?;
    let idx = s.rfind("-a")?;
    let tail = &s[idx + 2..];
    if tail.is_empty() || !tail.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    tail.parse::<u32>().ok()
}

fn is_pipeline_rework_fork(
    role: Option<&str>,
    label: Option<&str>,
    parent_fork_id: Option<&str>,
    meta: &serde_json::Map<String, serde_json::Value>,
) -> bool {
    if meta.get("rework").and_then(serde_json::Value::as_bool) == Some(true) {
        return true;
    }
    if meta
        .get("pipeline_attempt")
        .and_then(serde_json::Value::as_i64)
        .is_some_and(|a| a >= 1)
    {
        return true;
    }
    if role == Some("coder") {
        if parent_fork_id.is_some() {
            return true;
        }
        if parse_label_attempt(label).is_some_and(|a| a >= 1) {
            return true;
        }
    }
    false
}

fn is_failed_or_rerouted_fork(status: Option<&str>, neon_verdict: Option<&str>) -> bool {
    matches!(
        status,
        Some("fail" | "abandoned" | "rerouted" | "backprop_fail" | "interrupted")
    ) || neon_verdict == Some("fail")
}

/// sharp 패스트패스 비교 대상 코호트 키(`explore_read` | `code_search`만 허용, 쓰기 태스크 비교 금지).
fn sharp_cohort_key(task_kind: Option<&str>, route: &str, tool_class: &str) -> Option<&'static str> {
    match task_kind {
        Some("explore_read") => Some("explore_read"),
        Some("code_search") => Some("code_search"),
        Some(_) => None,
        None => {
            if route == "file_select" && tool_class == "file_read" {
                Some("explore_read")
            } else if route == "file_select" && tool_class == "code_search" {
                Some("code_search")
            } else {
                None
            }
        }
    }
}

/// `dg stats --savings` Substitution Paradox 순절감 토큰 회계(읽기 전용, Zero-Migration Phase 1).
///
/// - 사실치(`C_introduced`)와 반사실치(`C_removed`)를 엄격 분리한다.
/// - 모든 버킷은 `all_tokens`(캐시 포함)·`uncached_tokens`·`usd`(C-1 준수)를 동시 산출한다.
/// - 가드(`MIN_BASELINE_SAMPLES`, `MAX_WRAP_UNKNOWN_RATIO`, `MIN_ROLE_ATTRIBUTION_RATIO`) 미충족 시
///   순절감 판정은 `InsufficientData`로 고정하고 누락 사유를 `warnings`에 명시한다.
pub fn compute_savings_stats(db: &Connection, opts: &SavingsStatsOptions) -> SavingsStatsResult {
    let mut out = SavingsStatsResult::default();
    if !has_table(db, "decision_events")
        || !has_table(db, "forks")
        || !has_column(db, "decision_events", "cost_status")
    {
        out.warnings
            .push("schema_v1: token/cost columns unavailable".to_string());
        return out;
    }
    out.schema_v1 = false;

    let now_ms = now_ms_of(opts.now_ms);
    let since_ms: Option<i64> = opts.days.map(|d| now_ms - d * 86_400_000);
    let has_project_filter = opts.project_id.is_some();

    // ---------- 1. C_introduced (wrap / 토큰 보유 decision_events — 상호배타 버킷) ----------
    let mut ev_conds: Vec<&str> = vec![
        "(e.source = 'wrap' OR (COALESCE(e.input_tokens, 0) + COALESCE(e.output_tokens, 0) + COALESCE(e.cache_read_tokens, 0) + COALESCE(e.cache_write_tokens, 0)) > 0)",
    ];
    let mut ev_params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    if let Some(pid) = &opts.project_id {
        ev_conds.push("e.project_id = ?");
        ev_params.push(Box::new(pid.clone()));
    }
    if let Some(since) = since_ms {
        ev_conds.push("e.created_at_ms >= ?");
        ev_params.push(Box::new(since));
    }
    let ev_sql = format!(
        "SELECT e.source, e.tool_name, e.ok, e.is_retry,
                e.input_tokens, e.output_tokens, e.cache_read_tokens, e.cache_write_tokens,
                e.cost_usd, e.cost_status,
                f.status, f.neon_verdict, f.metadata_json
           FROM decision_events e
           LEFT JOIN forks f ON f.fork_id = e.fork_id
          WHERE {}",
        ev_conds.join(" AND ")
    );
    type EvRow = (
        String,
        String,
        i64,
        i64,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<i64>,
        Option<f64>,
        String,
        Option<String>,
        Option<String>,
        Option<String>,
    );
    let ev_rows: Vec<EvRow> = match db.prepare(ev_sql.as_str()) {
        Ok(mut stmt) => stmt
            .query_map(
                rusqlite::params_from_iter(ev_params.iter().map(|p| p.as_ref())),
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                        r.get(11)?,
                        r.get(12)?,
                    ))
                },
            )
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };

    for (
        source,
        tool_name,
        ok,
        is_retry,
        in_tok,
        out_tok,
        cr_tok,
        cw_tok,
        cost_usd,
        cost_status,
        fork_status,
        fork_neon,
        meta_raw,
    ) in ev_rows
    {
        let meta = parse_meta_obj(meta_raw.as_deref());
        let role_owned = meta_nonempty_str(&meta, "role").map(|s| s.to_ascii_lowercase());
        let role = role_owned.as_deref();
        let label = meta_nonempty_str(&meta, "label");
        let parent_fork_id = meta_nonempty_str(&meta, "parent_fork_id");

        let ti = in_tok.unwrap_or(0);
        let to_ = out_tok.unwrap_or(0);
        let tcr = cr_tok.unwrap_or(0);
        let tcw = cw_tok.unwrap_or(0);
        let all_tok = ti.max(0) + to_.max(0) + tcr.max(0) + tcw.max(0);
        let tokens_missing =
            in_tok.is_none() && out_tok.is_none() && cr_tok.is_none() && cw_tok.is_none();
        let is_unpriced_or_unknown =
            cost_status == "unknown" || (cost_usd.is_none() && all_tok > 0);

        if source == "wrap" {
            out.wrap_events += 1;
            if cost_status == "unknown" || tokens_missing {
                out.wrap_unknown_events += 1;
            }
            if role.is_some() {
                out.role_attributed_events += 1;
            }
        }

        let failed_fork = is_failed_or_rerouted_fork(fork_status.as_deref(), fork_neon.as_deref());
        if tool_name == "dg_wrap_retry"
            || is_retry != 0
            || is_pipeline_rework_fork(role, label, parent_fork_id, &meta)
        {
            out.introduced.rework_and_retry.add_event(
                ti,
                to_,
                tcr,
                tcw,
                cost_usd,
                is_unpriced_or_unknown,
            );
        } else if role == Some("explore") {
            out.introduced.explore_workers.add_event(
                ti,
                to_,
                tcr,
                tcw,
                cost_usd,
                is_unpriced_or_unknown,
            );
        } else if matches!(role, Some("verifier" | "advisor" | "advisor-g3")) {
            out.introduced.verification_gates.add_event(
                ti,
                to_,
                tcr,
                tcw,
                cost_usd,
                is_unpriced_or_unknown,
            );
        } else if matches!(role, Some("sublead" | "lead")) {
            if ok == 0 || failed_fork {
                out.introduced.failed_or_rerouted_waste.add_event(
                    ti,
                    to_,
                    tcr,
                    tcw,
                    cost_usd,
                    is_unpriced_or_unknown,
                );
            }
        } else if role == Some("coder") && ok == 1 && !failed_fork {
            out.productive_coder
                .add_event(ti, to_, tcr, tcw, cost_usd, is_unpriced_or_unknown);
        } else if ok == 0 || failed_fork {
            out.introduced.failed_or_rerouted_waste.add_event(
                ti,
                to_,
                tcr,
                tcw,
                cost_usd,
                is_unpriced_or_unknown,
            );
        } else if role.is_none() {
            out.introduced.unattributed_wrap.add_event(
                ti,
                to_,
                tcr,
                tcw,
                cost_usd,
                is_unpriced_or_unknown,
            );
        }
    }

    // ---------- 2. Forks 스캔: decision_api 비용 + 3개 레버 대상·기준선 코호트 ----------
    let mut fork_params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
    let fork_where = if let Some(since) = since_ms {
        fork_params.push(Box::new(since));
        " WHERE f.created_at_ms >= ?"
    } else {
        ""
    };
    let has_attempt_col = has_column(db, "forks", "attempt");
    let attempt_expr = if has_attempt_col { "f.attempt" } else { "1" };
    let fork_sql = format!(
        "SELECT f.fork_id, f.project_id, f.route, f.tool_class, f.decision, f.forced_split,
                f.status, f.neon_verdict, {attempt_expr}, f.created_at_ms, f.metadata_json,
                COALESCE(e.in_tok, 0), COALESCE(e.out_tok, 0), COALESCE(e.cr_tok, 0), COALESCE(e.cw_tok, 0),
                COALESCE(e.known_usd, 0.0), COALESCE(e.unpriced_cnt, 0), COALESCE(e.ev_cnt, 0)
           FROM forks f
           LEFT JOIN (
             SELECT fork_id,
                    SUM(COALESCE(input_tokens, 0))       AS in_tok,
                    SUM(COALESCE(output_tokens, 0))      AS out_tok,
                    SUM(COALESCE(cache_read_tokens, 0))  AS cr_tok,
                    SUM(COALESCE(cache_write_tokens, 0)) AS cw_tok,
                    SUM(COALESCE(cost_usd, 0.0))         AS known_usd,
                    SUM(CASE WHEN cost_status = 'unknown'
                              OR (cost_usd IS NULL
                                  AND (COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0)
                                       + COALESCE(cache_read_tokens, 0) + COALESCE(cache_write_tokens, 0)) > 0)
                             THEN 1 ELSE 0 END)          AS unpriced_cnt,
                    COUNT(*)                              AS ev_cnt
               FROM decision_events
              WHERE fork_id IS NOT NULL
                AND (source = 'wrap'
                     OR (COALESCE(input_tokens, 0) + COALESCE(output_tokens, 0)
                         + COALESCE(cache_read_tokens, 0) + COALESCE(cache_write_tokens, 0)) > 0)
              GROUP BY fork_id
           ) e ON e.fork_id = f.fork_id{fork_where}"
    );
    type ForkRow = (
        String,
        String,
        String,
        String,
        String,
        i64,
        String,
        Option<String>,
        i64,
        i64,
        Option<String>,
        i64,
        i64,
        i64,
        i64,
        f64,
        i64,
        i64,
    );
    let fork_rows: Vec<ForkRow> = match db.prepare(fork_sql.as_str()) {
        Ok(mut stmt) => stmt
            .query_map(
                rusqlite::params_from_iter(fork_params.iter().map(|p| p.as_ref())),
                |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                        r.get(9)?,
                        r.get(10)?,
                        r.get(11)?,
                        r.get(12)?,
                        r.get(13)?,
                        r.get(14)?,
                        r.get(15)?,
                        r.get(16)?,
                        r.get(17)?,
                    ))
                },
            )
            .map(|rows| rows.flatten().collect())
            .unwrap_or_default(),
        Err(_) => Vec::new(),
    };

    let mut decision_api_bucket = CostBucket::default();
    let mut sharp_counts: std::collections::BTreeMap<&'static str, i64> =
        std::collections::BTreeMap::new();
    let mut split_local: HashMap<&'static str, Vec<BaselineSample>> = HashMap::new();
    let mut split_global: HashMap<&'static str, Vec<BaselineSample>> = HashMap::new();
    let mut sublead_local: Vec<BaselineSample> = Vec::new();
    let mut sublead_global: Vec<BaselineSample> = Vec::new();
    let mut explore_local: Vec<BaselineSample> = Vec::new();
    let mut explore_global: Vec<BaselineSample> = Vec::new();

    // fork_id 단위 중복 제거 맵 — DB metadata_json.pipeline ↔ .herdr/pipelines/*.json 병합용
    let mut pipe_transitions_by_fork: HashMap<String, i64> = HashMap::new();
    let mut anchor_skipped_rework: HashMap<String, bool> = HashMap::new();
    let mut explored_rework: HashMap<String, bool> = HashMap::new();
    let mut parents_with_explore_child: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut fork_had_rework_in_scope: HashMap<String, bool> = HashMap::new();

    for (
        fork_id,
        project_id,
        route,
        tool_class,
        decision,
        forced_split,
        status,
        neon_verdict,
        attempt,
        _created_at_ms,
        meta_raw,
        in_tok,
        out_tok,
        cr_tok,
        cw_tok,
        known_usd,
        unpriced_cnt,
        ev_cnt,
    ) in fork_rows
    {
        let in_scope = opts.project_id.as_deref().map_or(true, |pid| project_id == pid);
        let meta = parse_meta_obj(meta_raw.as_deref());
        let role_owned = meta_nonempty_str(&meta, "role").map(|s| s.to_ascii_lowercase());
        let role = role_owned.as_deref();
        let task_kind = meta_nonempty_str(&meta, "task_kind");
        let parent_fork_id = meta_nonempty_str(&meta, "parent_fork_id");

        // (a) decision_api 비용 집계 (scope 내 fork만)
        if in_scope {
            if let Some(api_obj) = meta.get("decision_api").and_then(serde_json::Value::as_object) {
                let mode = api_obj
                    .get("mode")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or("");
                let api_in = api_obj
                    .get("input_tokens")
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(0)
                    .max(0);
                let api_usd_opt = api_obj
                    .get("cost_usd")
                    .and_then(serde_json::Value::as_f64)
                    .filter(|v| v.is_finite() && *v >= 0.0);
                let api_usd = api_usd_opt.unwrap_or(0.0);
                let unpriced = api_in > 0 && api_usd_opt.is_none();

                out.introduced.decision_api.total_calls += 1;
                out.introduced.decision_api.total_tokens.add(api_in, 0, 0, 0);
                out.introduced.decision_api.total_usd += api_usd;
                if mode == "shadow" {
                    out.introduced.decision_api.shadow_calls += 1;
                    out.introduced.decision_api.shadow_tokens.add(api_in, 0, 0, 0);
                    out.introduced.decision_api.shadow_usd += api_usd;
                } else if mode == "on" {
                    out.introduced.decision_api.on_calls += 1;
                    out.introduced.decision_api.on_tokens.add(api_in, 0, 0, 0);
                    out.introduced.decision_api.on_usd += api_usd;
                }
                decision_api_bucket.add_event(api_in, 0, 0, 0, api_usd_opt, unpriced);
            }
        }

        let all_tok = in_tok.max(0) + out_tok.max(0) + cr_tok.max(0) + cw_tok.max(0);
        let uncached_tok = in_tok.max(0) + out_tok.max(0);
        let usd_opt = if ev_cnt > 0 && unpriced_cnt == 0 {
            Some(known_usd)
        } else {
            None
        };
        let sample = BaselineSample {
            all_tokens: all_tok as f64,
            uncached_tokens: uncached_tok as f64,
            usd: usd_opt,
            forced_split: forced_split != 0,
        };

        // (b) Lever 1: sharp_fast_path 대상 & split 기준선 코호트
        if let Some(kind) = sharp_cohort_key(task_kind, &route, &tool_class) {
            if in_scope
                && decision == "sharp"
                && status == "ok"
                && neon_verdict.as_deref() != Some("fail")
            {
                *sharp_counts.entry(kind).or_insert(0) += 1;
            }
            if decision == "split" && all_tok > 0 {
                split_global.entry(kind).or_default().push(sample.clone());
                if in_scope {
                    split_local.entry(kind).or_default().push(sample.clone());
                }
            }
        }

        // (c) Lever 2 기준선: 실측 role='sublead' 1회 웨이크
        if role == Some("sublead") && status == "ok" && all_tok > 0 {
            sublead_global.push(sample.clone());
            if in_scope {
                sublead_local.push(sample.clone());
            }
        }

        // (d) Lever 3 기준선: 실측 explore_workers
        if role == Some("explore") && all_tok > 0 {
            explore_global.push(sample.clone());
            if in_scope {
                explore_local.push(sample.clone());
            }
        }

        // (e) scope 내 파이프라인 요약 미러링 및 explore_anchor_skip 코호트
        if in_scope {
            let meta_rework_cnt = meta
                .get("rework_count")
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0);
            let pipe_obj = meta.get("pipeline").and_then(serde_json::Value::as_object);
            let pipe_attempt = pipe_obj
                .and_then(|p| p.get("attempt"))
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(0);
            let had_rework = attempt >= 2
                || meta_rework_cnt >= 1
                || pipe_attempt >= 1
                || status == "backprop_fail"
                || neon_verdict.as_deref() == Some("fail");
            fork_had_rework_in_scope.insert(fork_id.clone(), had_rework);

            if role == Some("explore") {
                if let Some(pf) = parent_fork_id {
                    parents_with_explore_child.insert(pf.to_string());
                }
            }
            if let Some(pobj) = pipe_obj {
                let zt = if let Some(ts_arr) =
                    pobj.get("transition_ts_ms").and_then(serde_json::Value::as_array)
                {
                    ts_arr
                        .iter()
                        .filter_map(serde_json::Value::as_i64)
                        .filter(|ts| since_ms.map_or(true, |s| *ts >= s))
                        .count() as i64
                } else {
                    pobj.get("zero_token_transitions")
                        .and_then(serde_json::Value::as_i64)
                        .unwrap_or(0)
                        .max(0)
                };
                if zt > 0 {
                    pipe_transitions_by_fork.insert(fork_id.clone(), zt);
                }
                if pobj
                    .get("explore_skip_reason")
                    .and_then(serde_json::Value::as_str)
                    == Some("anchors_present")
                {
                    anchor_skipped_rework.insert(fork_id.clone(), had_rework);
                }
            }
            match meta_nonempty_str(&meta, "explore_decision") {
                Some("skipped_anchors") => {
                    anchor_skipped_rework.insert(fork_id.clone(), had_rework);
                }
                Some("suggested_explore") => {
                    explored_rework.insert(fork_id.clone(), had_rework);
                }
                _ => {}
            }
        }
    }
    for pf in parents_with_explore_child {
        if !anchor_skipped_rework.contains_key(&pf) {
            let rw = fork_had_rework_in_scope.get(&pf).copied().unwrap_or(false);
            explored_rework.insert(pf, rw);
        }
    }

    // (f) 선택적 `<project_dir>/.herdr/pipelines/*.json` 읽기전용 스캔(fork_id 기준 중복 제거)
    if let Some(dir) = &opts.project_dir {
        let pipe_dir = dir.join(crate::pipeline::DEFAULT_STATE_DIR);
        if let Ok(entries) = std::fs::read_dir(&pipe_dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("json") {
                    continue;
                }
                let Ok(raw) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let Ok(st) = serde_json::from_str::<crate::pipeline::PipelineState>(&raw) else {
                    continue;
                };
                let mtime_ms = entry
                    .metadata()
                    .ok()
                    .and_then(|m| m.modified().ok())
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_millis() as i64);
                let zt = st.zero_token_transitions(since_ms, mtime_ms);
                if zt > 0 {
                    let prev = pipe_transitions_by_fork.get(&st.fork_id).copied().unwrap_or(0);
                    pipe_transitions_by_fork.insert(st.fork_id.clone(), prev.max(zt));
                }
                let in_win = match since_ms {
                    None => true,
                    Some(since) => st
                        .history
                        .first()
                        .and_then(|t| t.ts_ms)
                        .or(mtime_ms)
                        .is_some_and(|ts| ts >= since),
                };
                if in_win {
                    let had_rework = st.attempt >= 1
                        || fork_had_rework_in_scope
                            .get(&st.fork_id)
                            .copied()
                            .unwrap_or(false);
                    if st.explore_skip_reason.as_deref() == Some("anchors_present") {
                        anchor_skipped_rework.insert(st.fork_id.clone(), had_rework);
                    } else if st.context_map_path.is_some()
                        || st
                            .history
                            .iter()
                            .any(|t| t.action == "spawn_explore" || t.event == "explore_exited")
                    {
                        explored_rework.insert(st.fork_id.clone(), had_rework);
                    }
                }
            }
        }
    }

    // ---------- 3. C_introduced 총합 및 사실적 오버헤드 비율 ----------
    let mut total_intro = CostBucket::default();
    total_intro.merge(&decision_api_bucket);
    total_intro.merge(&out.introduced.explore_workers);
    total_intro.merge(&out.introduced.verification_gates);
    total_intro.merge(&out.introduced.rework_and_retry);
    total_intro.merge(&out.introduced.failed_or_rerouted_waste);
    total_intro.merge(&out.introduced.unattributed_wrap);
    out.introduced.total = total_intro;

    let denom_overhead =
        out.productive_coder.tokens.all_tokens + out.introduced.total.tokens.all_tokens;
    out.overhead_token_ratio = if denom_overhead > 0 {
        Some(out.introduced.total.tokens.all_tokens as f64 / denom_overhead as f64)
    } else {
        None
    };

    out.wrap_unknown_ratio = if out.wrap_events > 0 {
        Some(out.wrap_unknown_events as f64 / out.wrap_events as f64)
    } else {
        None
    };
    out.role_attribution_ratio = if out.wrap_events > 0 {
        Some(out.role_attributed_events as f64 / out.wrap_events as f64)
    } else {
        None
    };

    // ---------- 4. C_removed — 3개 레버 (+ 중첩 훅 존재 시 4번째 pi_edg_ccs 관측치) ----------
    // Lever 1: sharp_fast_path
    let sharp_lever = {
        let total_sharp_events: i64 = sharp_counts.values().copied().sum();
        let mut lever_warnings = Vec::new();
        if total_sharp_events == 0 {
            RemovedLeverResult {
                lever: "sharp_fast_path".to_string(),
                event_count: 0,
                baseline: BaselineEstimate {
                    basis: BaselineBasis::InsufficientData,
                    sample_count: 0,
                    median_all_tokens: None,
                    iqr_all_tokens: None,
                    median_uncached_tokens: None,
                    median_usd: None,
                    cohort_label: "split(explore_read|code_search)".to_string(),
                },
                estimated_all_tokens: Some(0),
                estimated_uncached_tokens: Some(0),
                estimated_usd: Some(0.0),
                warnings: lever_warnings,
            }
        } else {
            let mut all_ok = true;
            let mut est_all = 0.0_f64;
            let mut est_uncached = 0.0_f64;
            let mut all_uncached_ok = true;
            let mut est_usd = 0.0_f64;
            let mut all_usd_ok = true;
            let mut total_samples = 0usize;
            let mut any_global = false;
            let mut single_est: Option<BaselineEstimate> = None;
            let mut labels = Vec::new();

            for (&kind, &cnt) in &sharp_counts {
                if cnt <= 0 {
                    continue;
                }
                let loc = split_local.get(kind).map(Vec::as_slice).unwrap_or(&[]);
                let glob = split_global.get(kind).map(Vec::as_slice).unwrap_or(&[]);
                let (est, forced_ratio) = build_baseline_estimate(
                    loc,
                    glob,
                    has_project_filter,
                    &format!("local:split:{kind}"),
                    &format!("global:split:{kind}"),
                );
                if est.basis == BaselineBasis::MeasuredGlobal {
                    any_global = true;
                }
                if est.basis == BaselineBasis::InsufficientData {
                    all_ok = false;
                    lever_warnings.push(format!(
                        "sharp_fast_path({kind}): baseline split samples={} < {MIN_BASELINE_SAMPLES}",
                        est.sample_count
                    ));
                } else {
                    if forced_ratio > 0.5 {
                        lever_warnings.push(format!(
                            "sharp_fast_path({kind}): {:.0}% of split baseline samples are forced_split (potential upward bias)",
                            forced_ratio * 100.0
                        ));
                    }
                    total_samples += est.sample_count;
                    labels.push(est.cohort_label.clone());
                    est_all += cnt as f64 * est.median_all_tokens.unwrap_or(0.0);
                    match est.median_uncached_tokens {
                        Some(mu) => est_uncached += cnt as f64 * mu,
                        None => all_uncached_ok = false,
                    }
                    match est.median_usd {
                        Some(mu) => est_usd += cnt as f64 * mu,
                        None => all_usd_ok = false,
                    }
                }
                if sharp_counts.len() == 1 {
                    single_est = Some(est);
                }
            }

            let baseline = if let Some(se) = single_est {
                se
            } else if all_ok {
                BaselineEstimate {
                    basis: if any_global {
                        BaselineBasis::MeasuredGlobal
                    } else {
                        BaselineBasis::MeasuredLocal
                    },
                    sample_count: total_samples,
                    median_all_tokens: Some(est_all / total_sharp_events as f64),
                    iqr_all_tokens: None,
                    median_uncached_tokens: all_uncached_ok
                        .then_some(est_uncached / total_sharp_events as f64),
                    median_usd: all_usd_ok.then_some(
                        ((est_usd / total_sharp_events as f64) * 1e8).round() / 1e8,
                    ),
                    cohort_label: labels.join("+"),
                }
            } else {
                BaselineEstimate {
                    basis: BaselineBasis::InsufficientData,
                    sample_count: total_samples,
                    median_all_tokens: None,
                    iqr_all_tokens: None,
                    median_uncached_tokens: None,
                    median_usd: None,
                    cohort_label: "split(explore_read|code_search)".to_string(),
                }
            };

            RemovedLeverResult {
                lever: "sharp_fast_path".to_string(),
                event_count: total_sharp_events,
                baseline,
                estimated_all_tokens: all_ok.then_some(est_all.round() as i64),
                estimated_uncached_tokens: (all_ok && all_uncached_ok)
                    .then_some(est_uncached.round() as i64),
                estimated_usd: (all_ok && all_usd_ok)
                    .then_some((est_usd * 1e8).round() / 1e8),
                warnings: lever_warnings,
            }
        }
    };

    // Lever 2: pipeline_zero_token
    let pipeline_lever = {
        let event_count: i64 = pipe_transitions_by_fork.values().copied().sum();
        let mut lever_warnings = Vec::new();
        let (mut est, _) = build_baseline_estimate(
            &sublead_local,
            &sublead_global,
            has_project_filter,
            "local:role=sublead",
            "global:role=sublead",
        );
        if est.basis == BaselineBasis::InsufficientData {
            if let Some(override_tok) = opts.sublead_wake_tokens.filter(|&v| v >= 0) {
                est = BaselineEstimate {
                    basis: BaselineBasis::UserOverride,
                    sample_count: 0,
                    median_all_tokens: Some(override_tok as f64),
                    iqr_all_tokens: None,
                    median_uncached_tokens: None,
                    median_usd: None,
                    cohort_label: "user_override(--sublead-wake-tokens)".to_string(),
                };
            }
        }
        let (est_all, est_uncached, est_usd) = if event_count == 0 {
            (Some(0), Some(0), Some(0.0))
        } else if let Some(med_all) = est.median_all_tokens {
            let ea = (event_count as f64 * med_all).round() as i64;
            let eu = est
                .median_uncached_tokens
                .map(|m| (event_count as f64 * m).round() as i64);
            let eusd = est
                .median_usd
                .map(|m| ((event_count as f64 * m) * 1e8).round() / 1e8);
            (Some(ea), eu, eusd)
        } else {
            lever_warnings.push(format!(
                "pipeline_zero_token: {} handoff(s) recorded but role=sublead baseline samples={} < {MIN_BASELINE_SAMPLES} (pass --sublead-wake-tokens <N> to override)",
                event_count, est.sample_count
            ));
            (None, None, None)
        };
        RemovedLeverResult {
            lever: "pipeline_zero_token".to_string(),
            event_count,
            baseline: est,
            estimated_all_tokens: est_all,
            estimated_uncached_tokens: est_uncached,
            estimated_usd: est_usd,
            warnings: lever_warnings,
        }
    };

    // Lever 3: explore_anchor_skip
    let anchor_skip_lever = {
        let event_count = anchor_skipped_rework.len() as i64;
        let mut lever_warnings = Vec::new();
        let (est, _) = build_baseline_estimate(
            &explore_local,
            &explore_global,
            has_project_filter,
            "local:role=explore",
            "global:role=explore",
        );
        // 스킵 코호트 rework율 vs 탐색 코호트 rework율 (> 10pp 경고)
        let skip_total = anchor_skipped_rework.len();
        let exp_total = explored_rework.len();
        if skip_total > 0 && exp_total > 0 {
            let skip_rw_rate =
                anchor_skipped_rework.values().filter(|&&r| r).count() as f64 / skip_total as f64;
            let exp_rw_rate =
                explored_rework.values().filter(|&&r| r).count() as f64 / exp_total as f64;
            if skip_rw_rate - exp_rw_rate > 0.10 {
                lever_warnings.push(format!(
                    "explore_anchor_skip: skipped cohort rework rate ({:.1}%) exceeds explored cohort ({:.1}%) by >10pp",
                    skip_rw_rate * 100.0,
                    exp_rw_rate * 100.0
                ));
            }
        }
        let (est_all, est_uncached, est_usd) = if event_count == 0 {
            (Some(0), Some(0), Some(0.0))
        } else if let Some(med_all) = est.median_all_tokens {
            let ea = (event_count as f64 * med_all).round() as i64;
            let eu = est
                .median_uncached_tokens
                .map(|m| (event_count as f64 * m).round() as i64);
            let eusd = est
                .median_usd
                .map(|m| ((event_count as f64 * m) * 1e8).round() / 1e8);
            (Some(ea), eu, eusd)
        } else {
            lever_warnings.push(format!(
                "explore_anchor_skip: {} skip(s) recorded but role=explore baseline samples={} < {MIN_BASELINE_SAMPLES}",
                event_count, est.sample_count
            ));
            (None, None, None)
        };
        RemovedLeverResult {
            lever: "explore_anchor_skip".to_string(),
            event_count,
            baseline: est,
            estimated_all_tokens: est_all,
            estimated_uncached_tokens: est_uncached,
            estimated_usd: est_usd,
            warnings: lever_warnings,
        }
    };

    // Optional 4th lever (Phase 1 telemetry count): pi_edg_ccs nested hook rows
    let nested_hook_count: i64 = {
        let mut conds = vec!["source = 'hook'", "ok = 1", "dedupe_key LIKE 'hook:nested:%'"];
        let mut params: Vec<Box<dyn rusqlite::types::ToSql>> = Vec::new();
        if let Some(pid) = &opts.project_id {
            conds.push("project_id = ?");
            params.push(Box::new(pid.clone()));
        }
        if let Some(since) = since_ms {
            conds.push("created_at_ms >= ?");
            params.push(Box::new(since));
        }
        let sql = format!(
            "SELECT COUNT(*) FROM decision_events WHERE {}",
            conds.join(" AND ")
        );
        db.query_row(
            sql.as_str(),
            rusqlite::params_from_iter(params.iter().map(|p| p.as_ref())),
            |r| r.get::<_, i64>(0),
        )
        .unwrap_or(0)
    };

    let core_levers = vec![sharp_lever, pipeline_lever, anchor_skip_lever];
    for l in &core_levers {
        out.warnings.extend(l.warnings.iter().cloned());
    }

    // ---------- 5. Substitution Paradox 판정 가드 ----------
    let mut guard_failed = false;
    if let Some(r) = out.wrap_unknown_ratio {
        if r > MAX_WRAP_UNKNOWN_RATIO {
            guard_failed = true;
            out.warnings.push(format!(
                "wrap_unknown_ratio={:.1}% exceeds max {:.0}% ({}/{})",
                r * 100.0,
                MAX_WRAP_UNKNOWN_RATIO * 100.0,
                out.wrap_unknown_events,
                out.wrap_events
            ));
        }
    }
    if let Some(r) = out.role_attribution_ratio {
        if r < MIN_ROLE_ATTRIBUTION_RATIO {
            guard_failed = true;
            out.warnings.push(format!(
                "role_attribution_ratio={:.1}% below min {:.0}% ({}/{})",
                r * 100.0,
                MIN_ROLE_ATTRIBUTION_RATIO * 100.0,
                out.role_attributed_events,
                out.wrap_events
            ));
        }
    }
    let any_active_unquantified = core_levers
        .iter()
        .any(|l| l.event_count > 0 && l.estimated_all_tokens.is_none());
    if any_active_unquantified {
        guard_failed = true;
    }

    let any_activity = out.introduced.total.tokens.all_tokens > 0
        || out.productive_coder.tokens.all_tokens > 0
        || core_levers.iter().any(|l| l.event_count > 0);
    if !any_activity {
        guard_failed = true;
        out.warnings
            .push("no wrap, decision_api, or pipeline activity in window".to_string());
    }

    if !guard_failed {
        let removed_all: i64 = core_levers
            .iter()
            .filter_map(|l| l.estimated_all_tokens)
            .sum();
        let all_uncached_present = core_levers
            .iter()
            .all(|l| l.estimated_uncached_tokens.is_some());
        let removed_uncached: Option<i64> = all_uncached_present.then(|| {
            core_levers
                .iter()
                .filter_map(|l| l.estimated_uncached_tokens)
                .sum()
        });
        let all_usd_present = core_levers.iter().all(|l| l.estimated_usd.is_some());
        let removed_usd: Option<f64> = all_usd_present.then(|| {
            let s: f64 = core_levers.iter().filter_map(|l| l.estimated_usd).sum();
            (s * 1e8).round() / 1e8
        });

        let c_intro_all = out.introduced.total.tokens.all_tokens;
        let net_all = removed_all - c_intro_all;
        let scale = c_intro_all.max(removed_all) as f64;
        let verdict = if scale == 0.0 || (net_all.abs() as f64 / scale) <= BREAKEVEN_BAND {
            ParadoxVerdict::BreakEven
        } else if net_all > 0 {
            ParadoxVerdict::NetPositive
        } else {
            ParadoxVerdict::NetNegative
        };

        out.removed_all_tokens = Some(removed_all);
        out.removed_uncached_tokens = removed_uncached;
        out.removed_usd = removed_usd;
        out.net_saved_all_tokens = Some(net_all);
        out.net_saved_uncached_tokens =
            removed_uncached.map(|ru| ru - out.introduced.total.tokens.uncached_tokens);
        out.net_saved_usd = match (removed_usd, out.introduced.total.usd) {
            (Some(ru), Some(iu)) => Some(((ru - iu) * 1e8).round() / 1e8),
            _ => None,
        };
        out.verdict = verdict;
    }

    out.levers = core_levers;
    if nested_hook_count > 0 {
        let note = format!(
            "pi_edg_ccs: {nested_hook_count} nested tool call(s) recorded (Phase 2 per-turn baseline not yet active)"
        );
        out.warnings.push(note.clone());
        out.levers.push(RemovedLeverResult {
            lever: "pi_edg_ccs".to_string(),
            event_count: nested_hook_count,
            baseline: BaselineEstimate {
                basis: BaselineBasis::InsufficientData,
                sample_count: 0,
                median_all_tokens: None,
                iqr_all_tokens: None,
                median_uncached_tokens: None,
                median_usd: None,
                cohort_label: "hook:nested:*".to_string(),
            },
            estimated_all_tokens: None,
            estimated_uncached_tokens: None,
            estimated_usd: None,
            warnings: vec![note],
        });
    }

    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::{migrate_v1_tables, open_db, OpenDbOptions};
    use crate::roster::{builtin_roster_config, RolePricingSpec};
    use crate::testutil::temp_dir;
    use std::collections::BTreeMap;

    /// 테스트용 입력 축약 — 프로필만 갈아끼운다(나머지 옵션은 기본값).
    fn thr<'a>(profile: &'a RosterProfile) -> DynamicSharpThresholdInput<'a> {
        DynamicSharpThresholdInput {
            profile,
            bucket_usage: None,
            switch_cost: None,
            floor: None,
            ceil: None,
        }
    }

    fn spec_with_cost(rel: f64) -> RoleWorkerSpec {
        RoleWorkerSpec {
            pricing: Some(RolePricingSpec { relative_cost: Some(rel), ..Default::default() }),
            ..Default::default()
        }
    }

    fn empty_profile() -> RosterProfile {
        RosterProfile {
            description: None,
            fallback_profile: None,
            daily_turn_budgets: None,
            roles: HashMap::new(),
        }
    }

    fn quota_saver_profile() -> RosterProfile {
        builtin_roster_config().profiles.get("quota-saver").cloned().unwrap()
    }

    #[test]
    fn quota_multiplier_curve_boundaries() {
        assert_eq!(compute_quota_multiplier(0.0, 20.0), 1.0, "budget 0% → 1.0");
        assert_eq!(compute_quota_multiplier(10.0, 20.0), 1.0, "budget 50% → 1.0");
        assert_eq!(compute_quota_multiplier(20.0, 20.0), 2.0, "budget 100% → 2.0");
        assert_eq!(compute_quota_multiplier(0.0, 0.0), 1.0, "budget 미정의 → 중립 1.0");
        assert_eq!(compute_quota_multiplier(5.0, -1.0), 1.0, "budget 음수 → 중립 1.0");
        assert!((compute_quota_multiplier(15.0, 20.0) - 1.25).abs() < 1e-12, "budget 75% → 1.25");
    }

    #[test]
    fn dynamic_threshold_quota_saver_matches_legacy_constant() {
        let profile = quota_saver_profile();
        let t = compute_dynamic_sharp_threshold(&thr(&profile));
        assert!((t.threshold - 0.7).abs() < 1e-12, "quota-saver θ={} — 기존 0.70 상수와 일치", t.threshold);
        assert!((t.explore_cost - 1.0).abs() < 1e-12);
        assert!((t.lead_cost - 5.0).abs() < 1e-12);
        assert_eq!(t.explore_multiplier, 1.0);
        assert_eq!(t.lead_multiplier, 1.0);
    }

    #[test]
    fn dynamic_threshold_explicit_costs_match_relative_weights() {
        // 명시 relativeCost(explore 3.5, lead 5.0) → (3.5+1.5)/(5.0+1.5) ≈ 0.7692
        let mut profile = empty_profile();
        profile.roles.insert(RoleSlot::Lead, spec_with_cost(5.0));
        profile.roles.insert(RoleSlot::Explore, spec_with_cost(3.5));
        let t = compute_dynamic_sharp_threshold(&thr(&profile));
        assert!((t.threshold - 0.7692).abs() < 1e-3, "hybrid θ={}", t.threshold);
        assert!((t.explore_cost - 3.5).abs() < 1e-12);
        assert!((t.lead_cost - 5.0).abs() < 1e-12);
    }

    #[test]
    fn dynamic_threshold_ceiling_clamp_and_quota_usage() {
        // 탐색이 리드보다 훨씬 비싼 프로필 → 0.90 상한 clamp
        let mut expensive = empty_profile();
        expensive.roles.insert(RoleSlot::Lead, spec_with_cost(1.0));
        expensive.roles.insert(RoleSlot::Explore, spec_with_cost(100.0));
        let t = compute_dynamic_sharp_threshold(&thr(&expensive));
        assert_eq!(t.threshold, 0.9, "explore >> lead → ceil 0.90 clamp");

        // claude-hybrid 유사(explore 3.5, lead 5.0, custom 버킷 예산 20) → ≈0.7692
        let mut budgets: BTreeMap<String, i64> = BTreeMap::new();
        budgets.insert("pi".to_string(), 20);
        let mut hybrid = empty_profile();
        hybrid.daily_turn_budgets = Some(budgets);
        hybrid.roles.insert(RoleSlot::Lead, spec_with_cost(5.0));
        hybrid.roles.insert(
            RoleSlot::Explore,
            RoleWorkerSpec {
                quota_bucket: Some("pi".to_string()),
                ..spec_with_cost(3.5)
            },
        );
        let cool = compute_dynamic_sharp_threshold(&thr(&hybrid));
        assert!((cool.threshold - 0.7692).abs() < 1e-3, "cool θ={}", cool.threshold);

        let mut usage: HashMap<String, i64> = HashMap::new();
        usage.insert("pi".to_string(), 20);
        let hot = compute_dynamic_sharp_threshold(&DynamicSharpThresholdInput {
            profile: &hybrid,
            bucket_usage: Some(&usage),
            ..thr(&hybrid)
        });
        assert_eq!(hot.explore_multiplier, 2.0, "pi 버킷 100% 소진 → κ=2.0");
        assert!((hot.explore_cost - 7.0).abs() < 1e-12);
        assert_eq!(hot.threshold, 0.9, "탐색 비용 급등 → 상한 clamp (8.5/6.5=1.31→0.90)");
    }

    #[test]
    fn cost_stats_unknown_disguise_guard_and_v1_safe() {
        let tmp = temp_dir("stats-cost");
        let path = tmp.join("decision.db");
        {
            let conn = open_db(Some(path.to_str().unwrap()), OpenDbOptions::default()).unwrap();
            for (i, (tokens, usd, status)) in [
                (Some(100_000i64), Some(1.0f64), "reported"),
                (Some(200_000), Some(0.5), "reported"),
                (Some(50_000), Some(0.25), "estimated"),
                (None, None, "unknown"),
                (None, None, "unknown"),
            ]
            .into_iter()
            .enumerate()
            {
                conn.execute(
                    "INSERT INTO decision_events
                       (project_id, source, route, tool_name, tool_class, ok, weight, is_retry, created_at_ms,
                        input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, cost_status)
                     VALUES ('p_cost', 'wrap', 'tool_select', 'x', 'shell_exec', 1, 1.0, 0, ?, ?, 1, 1, 1, ?, ?)",
                    rusqlite::params![1000 + i as i64, tokens, usd, status],
                )
                .unwrap();
            }
            let s = compute_cost_stats(
                &conn,
                &CostStatsOptions { project_id: Some("p_cost".to_string()), ..Default::default() },
            );
            assert!(!s.schema_v1);
            assert_eq!(s.total_events, 5);
            assert_eq!(s.by_status.reported, 2);
            assert_eq!(s.by_status.estimated, 1);
            assert_eq!(s.by_status.unknown, 2);
            assert!((s.reported_usd - 1.5).abs() < 1e-9, "reported 분리 합산");
            assert!((s.estimated_usd - 0.25).abs() < 1e-9);
            assert!((s.known_usd - 1.75).abs() < 1e-9);
            assert_eq!(s.unknown_events, 2);
            assert_eq!(s.total_usd_display, None, "불변식 C-1: unknown>0 → 총액 None ($0 위장 금지)");
            assert_eq!(s.tokens.input, 350_000);
            assert_eq!(s.per_status.reported.events, 2);
            assert_eq!(s.per_status.unknown.events, 2);
        }

        // v1 DB: cost_status 컬럼 부재 → 전 건 unknown 안전 반환
        let v1_path = tmp.join("v1.db");
        {
            let raw = Connection::open(&v1_path).unwrap();
            migrate_v1_tables(&raw).unwrap();
            raw.execute(
                "INSERT INTO decision_events (project_id, source, route, tool_name, tool_class, ok, weight, is_retry, created_at_ms)
                 VALUES ('p1', 'wrap', 'tool_select', 'x', 'shell_exec', 1, 1.0, 0, 1000)",
                [],
            )
            .unwrap();
            raw.execute(
                "INSERT INTO decision_events (project_id, source, route, tool_name, tool_class, ok, weight, is_retry, created_at_ms)
                 VALUES ('p1', 'cli', 'tool_select', 'y', 'shell_exec', 1, 1.0, 0, 1100)",
                [],
            )
            .unwrap();
            let v1 = compute_cost_stats(&raw, &CostStatsOptions::default());
            assert!(v1.schema_v1, "v1 DB → schema_v1 마커");
            assert_eq!(v1.total_events, 2);
            assert_eq!(v1.unknown_events, 2);
            assert_eq!(v1.reported_usd, 0.0);
            assert_eq!(v1.estimated_usd, 0.0);
            assert_eq!(v1.total_usd_display, None, "v1 합계는 절대 표시 안 함");
            assert_eq!(v1.by_status.unknown, 2);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn cost_stats_known_only_sums_display_and_filters() {
        let tmp = temp_dir("stats-cost-known");
        let path = tmp.join("decision.db");
        {
            let conn = open_db(Some(path.to_str().unwrap()), OpenDbOptions::default()).unwrap();
            let now = 1_700_000_000_000i64;
            conn.execute(
                "INSERT INTO decision_events
                   (project_id, source, route, tool_name, tool_class, ok, weight, is_retry, created_at_ms,
                    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, cost_status)
                 VALUES ('p2', 'wrap', 'tool_select', 'x', 'shell_exec', 1, 1.0, 0, ?, 100, 50, 0, 0, 2.0, 'reported'),
                        ('p2', 'wrap', 'tool_select', 'x', 'shell_exec', 1, 1.0, 0, ?, 100, 50, 0, 0, 0.5, 'estimated'),
                        ('other', 'wrap', 'tool_select', 'x', 'shell_exec', 1, 1.0, 0, ?, 100, 50, 0, 0, 9.0, 'reported')",
                rusqlite::params![now - 1000, now - 900, now - 800],
            )
            .unwrap();
            let s = compute_cost_stats(
                &conn,
                &CostStatsOptions { project_id: Some("p2".to_string()), ..Default::default() },
            );
            assert_eq!(s.unknown_events, 0);
            assert_eq!(s.total_usd_display, Some(2.5), "전 건 known → 합계 2.5 표시");
            assert!((s.known_usd - 2.5).abs() < 1e-9);
            let s30 = compute_cost_stats(
                &conn,
                &CostStatsOptions {
                    project_id: Some("p2".to_string()),
                    days: Some(30),
                    now_ms: Some(now),
                    ..Default::default()
                },
            );
            assert_eq!(s30.total_events, 2, "days=30 윈도 안 2건");
            let none = compute_cost_stats(
                &conn,
                &CostStatsOptions { project_id: Some("p_none".to_string()), ..Default::default() },
            );
            assert_eq!(none.total_events, 0);
            assert_eq!(none.total_usd_display, Some(0.0), "unknown 0 + known 0 → 합계 0 허용");
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn union_intervals_merge_adjacent_and_drop_invalid() {
        let u = union_intervals_ms(&[
            UnionInterval { start: 0.0, end: 100.0 },
            UnionInterval { start: 50.0, end: 150.0 },
        ]);
        assert_eq!(u.union_ms, 150.0);
        assert_eq!(u.sum_ms, 200.0);
        assert_eq!(u.dropped, 0);

        let u2 = union_intervals_ms(&[
            UnionInterval { start: 0.0, end: 100.0 },
            UnionInterval { start: 150.0, end: 50.0 },  // 역전 → dropped
            UnionInterval { start: 100.0, end: 200.0 }, // 인접(s == curE) → 병합
        ]);
        assert_eq!(u2.dropped, 1);
        assert_eq!(u2.union_ms, 200.0, "[0,100]+[100,200] 인접 병합 → 빈틈 없는 200");
        assert_eq!(u2.sum_ms, 200.0);

        let u3 = union_intervals_ms(&[UnionInterval { start: f64::NAN, end: 1.0 }]);
        assert_eq!(u3.dropped, 1);
        assert_eq!(u3.union_ms, 0.0);
    }

    #[test]
    fn timing_stats_union_gain_coverage_and_v1_safe() {
        let tmp = temp_dir("stats-timing");
        let path = tmp.join("decision.db");
        {
            let conn = open_db(Some(path.to_str().unwrap()), OpenDbOptions::default()).unwrap();
            for fork in ["f1", "f2", "f3"] {
                conn.execute(
                    "INSERT INTO forks
                       (fork_id, project_id, project_label, route, tool_class, decision, forced_split, p_at_gate,
                        basis_at_gate, generation, attempt, status, closed_by, ttl_ms, created_at_ms, last_touch_ms, closed_at_ms)
                     VALUES (?, 'p_t', 'p_t', 'tool_select', 'shell_exec', 'sharp', 0, 0.8, 'prior', 1, 1, 'ok', 'worker', 600000, 0, 0, 200)",
                    [fork],
                )
                .unwrap();
            }
            let ins = "INSERT INTO fork_intervals (fork_id, attempt, phase, started_at_ms, ended_at_ms) VALUES (?, 1, ?, ?, ?)";
            conn.execute(ins, rusqlite::params!["f1", "exec", 0, 100]).unwrap();
            conn.execute(ins, rusqlite::params!["f1", "wait", 100, 200]).unwrap();
            conn.execute(ins, rusqlite::params!["f2", "exec", 50, 150]).unwrap();
            conn.execute(ins, rusqlite::params!["f2", "wait", 150, 200]).unwrap();
            // 윈도(nowMs=200) 이후 미래 구간 — clip 결과 end < start → dropped
            conn.execute(ins, rusqlite::params!["f1", "wait", 500, 600]).unwrap();

            let t = compute_timing_stats(
                &conn,
                &TimingStatsOptions {
                    project_id: Some("p_t".to_string()),
                    now_ms: Some(200),
                    ..Default::default()
                },
            );
            assert!(!t.intervals_unavailable);
            assert_eq!(t.execution_ms, 150.0, "exec 합집합 [0,100]∪[50,150] = 150");
            assert_eq!(t.sum_execution_ms, 200.0, "exec 단순 합 = 200");
            assert_eq!(t.parallel_gain_ms, 50.0, "병렬 절약 = 200−150 = 50");
            assert_eq!(t.wait_ms, 100.0, "wait 합집합 [100,200]∪[150,200] = 100");
            assert_eq!(t.wall_ms, 200.0, "전체 구간 0~200");
            assert_eq!(t.dropped, 1, "미래 구간 clip 후 end<start → dropped");
            assert_eq!(t.forks_total, 3);
            assert_eq!(t.forks_with_intervals, 2);
            assert!((t.coverage_ratio - 2.0 / 3.0).abs() < 1e-9, "coverage = 구간 보유 2 / 전체 3");
            assert_eq!(t.human_wait_ms, 0.0);
            assert_eq!(t.intervals, 5);
        }

        // v1 DB: fork_intervals 부재 → 안전 반환
        let v1_path = tmp.join("v1t.db");
        {
            let raw = Connection::open(&v1_path).unwrap();
            migrate_v1_tables(&raw).unwrap();
            let tv = compute_timing_stats(&raw, &TimingStatsOptions::default());
            assert!(tv.intervals_unavailable, "v1 → intervals_unavailable 마커");
            assert_eq!(tv.coverage_ratio, 0.0);
            assert_eq!(tv.execution_ms, 0.0);
            assert_eq!(tv.sum_execution_ms, 0.0);
            assert_eq!(tv.parallel_gain_ms, 0.0);
            assert_eq!(tv.wait_ms, 0.0);
            assert_eq!(tv.human_wait_ms, 0.0);
            assert_eq!(tv.wall_ms, 0.0);
            assert_eq!(tv.dropped, 0);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // ---------- Bug 2: C-1 unpriced estimated event guard ----------
    #[test]
    fn cost_stats_unpriced_estimated_events_block_total_usd_display() {
        let tmp = temp_dir("stats-cost-unpriced");
        let path = tmp.join("decision.db");
        {
            let conn = open_db(Some(path.to_str().unwrap()), OpenDbOptions::default()).unwrap();
            let now = 1_700_000_000_000i64;
            // 1) 정상 priced reported 행
            conn.execute(
                "INSERT INTO decision_events
                   (project_id, source, route, tool_name, tool_class, ok, weight, is_retry, created_at_ms,
                    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, cost_status)
                 VALUES ('p_unp', 'wrap', 'tool_select', 'dg_wrap', 'file_edit', 1, 1.0, 0, ?, 1000, 200, 0, 0, 0.5, 'reported')",
                [now - 2000],
            )
            .unwrap();
            // 2) 토큰 > 0이지만 단가표 부재로 cost_usd IS NULL인 estimated 행 → C-1 위반 차단 대상!
            conn.execute(
                "INSERT INTO decision_events
                   (project_id, source, route, tool_name, tool_class, ok, weight, is_retry, created_at_ms,
                    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, cost_status)
                 VALUES ('p_unp', 'wrap', 'tool_select', 'dg_wrap', 'file_edit', 1, 1.0, 0, ?, 5000, 500, 1000, 0, NULL, 'estimated')",
                [now - 1000],
            )
            .unwrap();
            // 3) 토큰이 0이고 cost_usd IS NULL인 행은 unpriced_token_events에 세지 않는다
            conn.execute(
                "INSERT INTO decision_events
                   (project_id, source, route, tool_name, tool_class, ok, weight, is_retry, created_at_ms,
                    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, cost_status)
                 VALUES ('p_unp', 'wrap', 'tool_select', 'dg_wrap', 'file_edit', 1, 1.0, 0, ?, 0, 0, 0, 0, NULL, 'estimated')",
                [now - 500],
            )
            .unwrap();

            let s = compute_cost_stats(
                &conn,
                &CostStatsOptions {
                    project_id: Some("p_unp".to_string()),
                    ..Default::default()
                },
            );
            assert_eq!(s.unknown_events, 0, "cost_status='unknown'은 0건");
            assert_eq!(s.unpriced_token_events, 1, "토큰>0 && cost_usd NULL 행 1건");
            assert!((s.known_usd - 0.5).abs() < 1e-9);
            assert_eq!(
                s.total_usd_display, None,
                "불변식 C-1: unpriced_token_events > 0 → total_usd_display 반드시 None"
            );
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // ---------- Phase 1 Savings Tests Helpers ----------
    #[allow(clippy::too_many_arguments)]
    fn insert_savings_fork_and_event(
        conn: &Connection,
        fork_id: &str,
        project_id: &str,
        route: &str,
        tool_class: &str,
        decision: &str,
        forced_split: i64,
        status: &str,
        neon_verdict: Option<&str>,
        meta: serde_json::Value,
        now_ms: i64,
        tool_name: &str,
        ok: i64,
        in_tok: i64,
        out_tok: i64,
        cr_tok: i64,
        cw_tok: i64,
        cost_usd: Option<f64>,
        cost_status: &str,
    ) {
        conn.execute(
            "INSERT INTO forks
               (fork_id, project_id, project_label, route, tool_class, decision, forced_split, p_at_gate,
                basis_at_gate, generation, attempt, status, closed_by, neon_verdict, ttl_ms, created_at_ms, last_touch_ms, closed_at_ms, metadata_json)
             VALUES (?1, ?2, ?2, ?3, ?4, ?5, ?6, 0.8, 'measured', 1, 1, ?7, 'worker', ?8, 600000, ?9, ?9, ?9, ?10)",
            rusqlite::params![
                fork_id,
                project_id,
                route,
                tool_class,
                decision,
                forced_split,
                status,
                neon_verdict,
                now_ms,
                meta.to_string(),
            ],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO decision_events
               (fork_id, project_id, source, route, tool_name, tool_class, ok, weight, is_retry, created_at_ms,
                input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, cost_status)
             VALUES (?1, ?2, 'wrap', ?3, ?4, ?5, ?6, 1.0, 0, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
            rusqlite::params![
                fork_id,
                project_id,
                route,
                tool_name,
                tool_class,
                ok,
                now_ms,
                in_tok,
                out_tok,
                cr_tok,
                cw_tok,
                cost_usd,
                cost_status,
            ],
        )
        .unwrap();
    }

    #[test]
    fn savings_introduced_disjoint_buckets_decision_api_and_overhead_ratio() {
        let tmp = temp_dir("stats-savings-intro");
        let path = tmp.join("decision.db");
        {
            let conn = open_db(Some(path.to_str().unwrap()), OpenDbOptions::default()).unwrap();
            let now = 1_700_000_000_000i64;
            // 1) productive coder (with decision_api shadow call on fork)
            insert_savings_fork_and_event(
                &conn,
                "fk_coder0",
                "p1",
                "file_select",
                "file_edit",
                "split",
                0,
                "ok",
                Some("pass"),
                serde_json::json!({
                    "role": "coder",
                    "label": "coder-fk_coder0-a0",
                    "decision_api": {"mode": "shadow", "ok": true, "input_tokens": 500, "cost_usd": 0.00005}
                }),
                now - 5000,
                "dg_wrap",
                1,
                10_000,
                2_000,
                3_000,
                0,
                Some(0.20),
                "reported",
            );
            // 2) explore worker (with decision_api on call)
            insert_savings_fork_and_event(
                &conn,
                "fk_exp1",
                "p1",
                "file_select",
                "file_read",
                "sharp",
                0,
                "ok",
                None,
                serde_json::json!({
                    "role": "explore",
                    "decision_api": {"mode": "on", "ok": true, "input_tokens": 300, "cost_usd": 0.00003}
                }),
                now - 4000,
                "dg_wrap",
                1,
                2_000,
                400,
                600,
                0,
                Some(0.02),
                "reported",
            );
            // 3) verifier gate
            insert_savings_fork_and_event(
                &conn,
                "fk_ver1",
                "p1",
                "file_select",
                "file_read",
                "split",
                0,
                "ok",
                None,
                serde_json::json!({"role": "verifier", "parent_fork_id": "fk_coder0"}),
                now - 3000,
                "dg_wrap",
                1,
                1_500,
                500,
                0,
                0,
                Some(0.03),
                "reported",
            );
            // 4) rework coder (attempt 1 with parent_fork_id) + dg_wrap_retry row
            insert_savings_fork_and_event(
                &conn,
                "fk_rw1",
                "p1",
                "file_select",
                "file_edit",
                "split",
                0,
                "ok",
                None,
                serde_json::json!({"role": "coder", "label": "coder-fk_coder0-a1", "parent_fork_id": "fk_coder0"}),
                now - 2000,
                "dg_wrap",
                1,
                4_000,
                1_000,
                0,
                0,
                Some(0.08),
                "reported",
            );
            conn.execute(
                "INSERT INTO decision_events
                   (fork_id, project_id, source, route, tool_name, tool_class, ok, weight, is_retry, created_at_ms,
                    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens, cost_usd, cost_status)
                 VALUES ('fk_rw1', 'p1', 'wrap', 'file_select', 'dg_wrap_retry', 'file_edit', 0, 1.0, 0, ?, 1000, 0, 0, 0, 0.01, 'reported')",
                [now - 2100],
            )
            .unwrap();
            // 5) failed coder waste
            insert_savings_fork_and_event(
                &conn,
                "fk_fail1",
                "p1",
                "file_select",
                "file_edit",
                "split",
                0,
                "fail",
                None,
                serde_json::json!({"role": "coder"}),
                now - 1000,
                "dg_wrap",
                0,
                2_500,
                500,
                0,
                0,
                Some(0.04),
                "reported",
            );
            // 6) unattributed wrap (no role)
            insert_savings_fork_and_event(
                &conn,
                "fk_unatt",
                "p1",
                "tool_select",
                "shell_exec",
                "split",
                0,
                "ok",
                None,
                serde_json::json!({}),
                now - 500,
                "dg_wrap",
                1,
                700,
                300,
                0,
                0,
                Some(0.01),
                "reported",
            );

            let res = compute_savings_stats(
                &conn,
                &SavingsStatsOptions {
                    project_id: Some("p1".to_string()),
                    days: Some(14),
                    now_ms: Some(now),
                    ..Default::default()
                },
            );
            assert!(!res.schema_v1);
            assert_eq!(res.introduced.decision_api.shadow_calls, 1);
            assert_eq!(res.introduced.decision_api.on_calls, 1);
            assert_eq!(res.introduced.decision_api.total_tokens.all_tokens, 800);
            assert_eq!(res.introduced.explore_workers.tokens.all_tokens, 3_000);
            assert_eq!(res.introduced.explore_workers.tokens.uncached_tokens, 2_400);
            assert_eq!(res.introduced.verification_gates.tokens.all_tokens, 2_000);
            assert_eq!(res.introduced.rework_and_retry.tokens.all_tokens, 6_000);
            assert_eq!(res.introduced.failed_or_rerouted_waste.tokens.all_tokens, 3_000);
            assert_eq!(res.introduced.unattributed_wrap.tokens.all_tokens, 1_000);
            // Disjoint sum exact check: 800 + 3000 + 2000 + 6000 + 3000 + 1000 = 15_800
            assert_eq!(res.introduced.total.tokens.all_tokens, 15_800);
            assert_eq!(res.productive_coder.tokens.all_tokens, 15_000);
            // Factual overhead ratio always computed even when verdict == InsufficientData
            let expected_ratio = 15_800.0 / (15_000.0 + 15_800.0);
            assert!((res.overhead_token_ratio.unwrap() - expected_ratio).abs() < 1e-9);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn savings_verdicts_net_positive_breakeven_net_negative_and_insufficient_data() {
        let now = 1_700_000_000_000i64;

        // Helper to seed 5 split explore_read baselines (median = 20_000 all_tokens, $0.20) + 1 sharp event
        let run_case = |tag: &str, sharp_tokens: i64, extra_waste: i64, n_baselines: usize| -> SavingsStatsResult {
            let tmp = temp_dir(tag);
            let path = tmp.join("decision.db");
            let res = {
                let conn = open_db(Some(path.to_str().unwrap()), OpenDbOptions::default()).unwrap();
                for i in 0..n_baselines {
                    let tok = 18_000 + (i as i64) * 1_000; // 18k, 19k, 20k, 21k, 22k → median 20_000
                    insert_savings_fork_and_event(
                        &conn,
                        &format!("fk_base_{i}"),
                        "p_v",
                        "file_select",
                        "file_read",
                        "split",
                        0,
                        "ok",
                        None,
                        serde_json::json!({"role": "lead", "task_kind": "explore_read"}),
                        now - 10_000 + i as i64,
                        "dg_wrap",
                        1,
                        tok,
                        0,
                        0,
                        0,
                        Some(0.20),
                        "reported",
                    );
                }
                insert_savings_fork_and_event(
                    &conn,
                    "fk_sharp_1",
                    "p_v",
                    "file_select",
                    "file_read",
                    "sharp",
                    0,
                    "ok",
                    None,
                    serde_json::json!({"role": "explore", "task_kind": "explore_read"}),
                    now - 1_000,
                    "dg_wrap",
                    1,
                    sharp_tokens,
                    0,
                    0,
                    0,
                    Some(0.03),
                    "reported",
                );
                if extra_waste > 0 {
                    insert_savings_fork_and_event(
                        &conn,
                        "fk_ver_waste",
                        "p_v",
                        "file_select",
                        "file_read",
                        "split",
                        0,
                        "ok",
                        None,
                        serde_json::json!({"role": "verifier", "task_kind": "single_edit"}),
                        now - 500,
                        "dg_wrap",
                        1,
                        extra_waste,
                        0,
                        0,
                        0,
                        Some(0.25),
                        "reported",
                    );
                }
                compute_savings_stats(
                    &conn,
                    &SavingsStatsOptions {
                        project_id: Some("p_v".to_string()),
                        days: Some(14),
                        now_ms: Some(now),
                        ..Default::default()
                    },
                )
            };
            let _ = std::fs::remove_dir_all(&tmp);
            res
        };

        // 1) NetPositive: C_removed = 20_000, C_introduced = 4_000 → net = +16_000
        let pos = run_case("sv-pos", 4_000, 0, 5);
        assert_eq!(pos.verdict, ParadoxVerdict::NetPositive);
        assert_eq!(pos.removed_all_tokens, Some(20_000));
        assert_eq!(pos.net_saved_all_tokens, Some(16_000));
        assert!((pos.net_saved_usd.unwrap() - 0.17).abs() < 1e-9);

        // 2) BreakEven: C_removed = 20_000, C_introduced = 19_500 → |net|/scale = 500/20000 = 2.5% <= 5%
        let be = run_case("sv-be", 19_500, 0, 5);
        assert_eq!(be.verdict, ParadoxVerdict::BreakEven);
        assert_eq!(be.net_saved_all_tokens, Some(500));

        // 3) NetNegative (Substitution Paradox!): C_removed = 20_000, C_introduced = 5_000 + 25_000 = 30_000 → net = -10_000
        let neg = run_case("sv-neg", 5_000, 25_000, 5);
        assert_eq!(neg.verdict, ParadoxVerdict::NetNegative);
        assert_eq!(neg.net_saved_all_tokens, Some(-10_000));

        // 4) InsufficientData: only 4 baseline samples (< MIN_BASELINE_SAMPLES = 5)
        let ins = run_case("sv-ins", 4_000, 0, 4);
        assert_eq!(ins.verdict, ParadoxVerdict::InsufficientData);
        assert_eq!(ins.net_saved_all_tokens, None);
        assert!(ins.warnings.iter().any(|w| w.contains("sharp_fast_path")));
    }

    #[test]
    fn savings_pipeline_sublead_override_vs_insufficient_and_anchor_skip_rework_warning() {
        let tmp = temp_dir("stats-savings-pipe");
        let path = tmp.join("decision.db");
        {
            let conn = open_db(Some(path.to_str().unwrap()), OpenDbOptions::default()).unwrap();
            let now = 1_700_000_000_000i64;
            // 5 explore workers for anchor_skip baseline (median = 6_000)
            for i in 0..5 {
                insert_savings_fork_and_event(
                    &conn,
                    &format!("fk_ex_{i}"),
                    "p_pipe",
                    "file_select",
                    "file_read",
                    "split",
                    0,
                    "ok",
                    None,
                    serde_json::json!({"role": "explore", "parent_fork_id": format!("fk_explored_{i}")}),
                    now - 10_000 + i,
                    "dg_wrap",
                    1,
                    4_000 + i * 1_000,
                    0,
                    0,
                    0,
                    Some(0.05),
                    "reported",
                );
                // Explored root forks (0% rework)
                insert_savings_fork_and_event(
                    &conn,
                    &format!("fk_explored_{i}"),
                    "p_pipe",
                    "file_select",
                    "file_edit",
                    "split",
                    0,
                    "ok",
                    Some("pass"),
                    serde_json::json!({"role": "coder", "explore_decision": "suggested_explore"}),
                    now - 9_000 + i,
                    "dg_wrap",
                    1,
                    10_000,
                    0,
                    0,
                    0,
                    Some(0.10),
                    "reported",
                );
            }
            // Anchor-skipped pipeline root fork with 4 zero-token transitions + rework (100% rework vs 0% explored → >10pp warning!)
            insert_savings_fork_and_event(
                &conn,
                "fk_root_skip",
                "p_pipe",
                "file_select",
                "file_edit",
                "split",
                0,
                "backprop_fail",
                Some("fail"),
                serde_json::json!({
                    "role": "coder",
                    "explore_decision": "skipped_anchors",
                    "pipeline": {
                        "phase": "ready_pr",
                        "attempt": 1,
                        "zero_token_transitions": 4,
                        "explore_skip_reason": "anchors_present"
                    }
                }),
                now - 2_000,
                "dg_wrap",
                1,
                8_000,
                0,
                0,
                0,
                Some(0.08),
                "reported",
            );

            // Without --sublead-wake-tokens: pipeline_zero_token has 0 sublead samples → InsufficientData, but factual count = 4!
            let no_ov = compute_savings_stats(
                &conn,
                &SavingsStatsOptions {
                    project_id: Some("p_pipe".to_string()),
                    days: Some(14),
                    now_ms: Some(now),
                    sublead_wake_tokens: None,
                    ..Default::default()
                },
            );
            assert_eq!(no_ov.verdict, ParadoxVerdict::InsufficientData);
            let pl = no_ov.levers.iter().find(|l| l.lever == "pipeline_zero_token").unwrap();
            assert_eq!(pl.event_count, 4);
            assert_eq!(pl.baseline.basis, BaselineBasis::InsufficientData);
            assert_eq!(pl.estimated_all_tokens, None);
            assert!(
                no_ov.warnings.iter().any(|w| w.contains("exceeds explored cohort")),
                "rework >10pp 경고: {:?}",
                no_ov.warnings
            );

            // With --sublead-wake-tokens 15000: pipeline_zero_token uses UserOverride → 4 * 15_000 = 60_000 + anchor_skip 6_000 = 66_000!
            let with_ov = compute_savings_stats(
                &conn,
                &SavingsStatsOptions {
                    project_id: Some("p_pipe".to_string()),
                    days: Some(14),
                    now_ms: Some(now),
                    sublead_wake_tokens: Some(15_000),
                    ..Default::default()
                },
            );
            let pl2 = with_ov.levers.iter().find(|l| l.lever == "pipeline_zero_token").unwrap();
            assert_eq!(pl2.baseline.basis, BaselineBasis::UserOverride);
            assert_eq!(pl2.estimated_all_tokens, Some(60_000));
            let sk2 = with_ov.levers.iter().find(|l| l.lever == "explore_anchor_skip").unwrap();
            assert_eq!(sk2.event_count, 1);
            assert_eq!(sk2.estimated_all_tokens, Some(6_000));
            // C_removed = 66_000, C_introduced = explore(30_000) + failed_coder(8_000) = 38_000 → net = +28_000 (NetPositive!)
            assert_eq!(with_ov.removed_all_tokens, Some(66_000));
            assert_eq!(with_ov.net_saved_all_tokens, Some(28_000));
            assert_eq!(with_ov.verdict, ParadoxVerdict::NetPositive);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn savings_pi_edg_ccs_nested_hook_count_and_v1_safe() {
        let tmp = temp_dir("stats-savings-ccs-v1");
        let path = tmp.join("decision.db");
        {
            let conn = open_db(Some(path.to_str().unwrap()), OpenDbOptions::default()).unwrap();
            let now = 1_700_000_000_000i64;
            conn.execute(
                "INSERT INTO decision_events
                   (dedupe_key, project_id, source, route, tool_name, tool_class, ok, weight, is_retry, created_at_ms)
                 VALUES ('hook:nested:c1:p1/1', 'p_ccs', 'hook', 'file_select', 'read', 'file_read', 1, 1.0, 0, ?1),
                        ('hook:nested:c1:p1/2', 'p_ccs', 'hook', 'file_select', 'edit', 'file_edit', 1, 1.0, 0, ?1),
                        ('hook:c1:top1', 'p_ccs', 'hook', 'file_select', 'read', 'file_read', 1, 1.0, 0, ?1)",
                [now - 100],
            )
            .unwrap();
            let res = compute_savings_stats(
                &conn,
                &SavingsStatsOptions {
                    project_id: Some("p_ccs".to_string()),
                    days: Some(14),
                    now_ms: Some(now),
                    ..Default::default()
                },
            );
            let ccs = res.levers.iter().find(|l| l.lever == "pi_edg_ccs").expect("4th lever present");
            assert_eq!(ccs.event_count, 2);
        }
        // v1 DB safe return
        let v1_path = tmp.join("v1s.db");
        {
            let raw = Connection::open(&v1_path).unwrap();
            migrate_v1_tables(&raw).unwrap();
            let res = compute_savings_stats(&raw, &SavingsStatsOptions::default());
            assert!(res.schema_v1);
            assert_eq!(res.verdict, ParadoxVerdict::InsufficientData);
        }
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
