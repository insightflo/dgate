//! `dg pipeline init|step|status|run` — 결정적 sublead 파이프라인 상태머신(0토큰).
//!
//! `dgate_core::pipeline`의 순수 상태머신을 파일 영속 상태(`.herdr/pipelines/<run_id>.json`)
//! 위에서 구동한다 — 상주 sublead LLM 없이 `coder → verifier → rework/advisor-g3 → READY_PR`
//! 전이를 계산하고, 재시도 소진·human 판정 등 에스컬레이션만 sublead LLM 단발 기동으로 넘긴다.
//!
//! 종료 코드:
//! - 0: 정상 전이(status 포함) / 1: 상태 파일 입출력·실행기 오류
//! - 2: 사용법 오류(필수 플래그 누락·알 수 없는 이벤트/서브커맨드·상태 파일 부재)
//! - 3: 파이프라인이 `Escalated`에 도달(fail-closed — sublead 단발 기동 필요 신호)
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command as ProcCommand;

use serde_json::{json, Value};

use crate::args::{bool_flag, optional_flag, parse_int_flag, require_flag, ParsedArgs, UsageError};
use crate::util::eprint_line;
use crate::util::prelude::*;
use dgate_core::pipeline::{
    self, canonical_failure_signature, check_scope_glob, FastGateConfig, FastGateStatus,
    HypothesisRedesignArtifact, PipelineAction, PipelineEvent, PipelineInit, PipelinePhase,
    PipelineState, VerificationFailureClass,
};
use dgate_core::roster;
use dgate_core::verdict::{
    self, EvidenceBundleRef, ValidateVerdictOptions, VerdictValidationResult,
};

pub fn cmd_pipeline(sub: Option<&str>, args: &ParsedArgs, json: bool) -> CmdResult {
    match sub {
        Some("init") => cmd_init(args, json),
        Some("step") => cmd_step(args, json),
        Some("status") => cmd_status(args, json),
        Some("run") => cmd_run(args, json),
        other => Err(DgError::Usage(UsageError(format!(
            "unknown pipeline subcommand: {} (allowed: init|step|status|run)",
            other.unwrap_or("(missing)")
        )))),
    }
}

/// `--state-dir` 또는 기본 `.herdr/pipelines`(cwd 상대).
fn state_dir(args: &ParsedArgs) -> PathBuf {
    optional_flag(args, "state-dir")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(pipeline::DEFAULT_STATE_DIR))
}

/// 파이프라인 요약 카운터를 루트 fork의 `forks.metadata_json.pipeline`에 fail-open 미러링한다.
/// DB 파일이 아직 없거나 잠겨 있으면 조용히 건너뛴다(신규 빈 DB 파일을 생성하지 않고, 파이프라인 실패 금지).
fn mirror_pipeline_state_to_db(db_path: Option<&str>, state: &PipelineState) {
    let resolved = dgate_core::db::resolve_db_path(db_path);
    if !resolved.exists() {
        return;
    }
    let Some(db) = dgate_core::db::open_db_safe(
        db_path,
        dgate_core::db::OpenDbOptions {
            read_only: false,
            busy_timeout_ms: Some(250),
        },
    ) else {
        return;
    };
    let mut pipe_obj = serde_json::Map::new();
    pipe_obj.insert("run_id".into(), json!(state.run_id));
    pipe_obj.insert("phase".into(), json!(state.phase.as_str()));
    pipe_obj.insert("attempt".into(), json!(state.attempt));
    pipe_obj.insert("redesign_count".into(), json!(state.redesign_count));
    pipe_obj.insert("max_redesigns".into(), json!(state.max_redesigns));
    if let Some(sig) = &state.last_failure_signature {
        pipe_obj.insert("last_failure_signature".into(), json!(sig));
    }
    if let Some(bundle) = &state.last_evidence_bundle {
        pipe_obj.insert("last_evidence_bundle".into(), json!(bundle));
    }
    pipe_obj.insert(
        "zero_token_transitions".into(),
        json!(state.zero_token_transitions(None, None)),
    );
    pipe_obj.insert(
        "escalated".into(),
        json!(state.phase == PipelinePhase::Escalated),
    );
    if let Some(ref reason) = state.explore_skip_reason {
        pipe_obj.insert("explore_skip_reason".into(), json!(reason));
    }
    let ts_list: Vec<i64> = state
        .history
        .iter()
        .filter(|t| t.action != "wake_sublead_escalation" && t.action != "none")
        .filter_map(|t| t.ts_ms)
        .collect();
    if !ts_list.is_empty() {
        pipe_obj.insert("transition_ts_ms".into(), json!(ts_list));
    }
    pipe_obj.insert("updated_at_ms".into(), json!(now_ms()));
    let mut patch = serde_json::Map::new();
    patch.insert("pipeline".into(), Value::Object(pipe_obj));
    let _ = dgate_core::engine::merge_fork_metadata(&db, &state.fork_id, &patch);
}

fn cmd_init(args: &ParsedArgs, json: bool) -> CmdResult {
    let fork_id = require_flag(args, "fork")?;
    let brief = require_flag(args, "brief")?;
    let branch = require_flag(args, "branch")?;
    let worktree = optional_flag(args, "worktree");
    let scope = optional_flag(args, "scope");
    let max_reworks = parse_int_flag(args, "max-reworks", pipeline::DEFAULT_MAX_REWORKS as i64)?;
    if max_reworks < 0 {
        return Err(DgError::Usage(UsageError(
            "--max-reworks must be >= 0".to_string(),
        )));
    }
    // 모델 계약 — 플래그 > 환경변수 > 빈 문자열(미지정은 이종 검사에서 fail-closed).
    let coder_model = optional_flag(args, "coder-model")
        .or_else(|| std::env::var("HERDR_CODER_MODEL").ok())
        .unwrap_or_default();
    let verifier_model = optional_flag(args, "verifier-model")
        .or_else(|| std::env::var("HERDR_VERIFIER_MODEL").ok())
        .unwrap_or_default();
    let explore_model = optional_flag(args, "explore-model")
        .or_else(|| std::env::var("HERDR_EXPLORE_MODEL").ok())
        .filter(|s| !s.trim().is_empty());

    // 사전 경량 탐색(Pre-Coder Explore) 결정:
    // `--skip-explore` → 끔, `--with-explore` → 켬, 미지정 시 브리프에 코드 앵커(파일:줄번호)가
    // 없을 때만 자동 활성화해 중량 코더가 전체 레포 탐색에 시간을 태우는 사고를 예방한다.
    let skip_explore = bool_flag(args, "skip-explore");
    let force_explore = bool_flag(args, "with-explore");
    let (auto_explore, explore_skip_reason) = if skip_explore {
        (false, Some("explicit_skip".to_string()))
    } else if force_explore {
        (true, None)
    } else {
        match std::fs::read_to_string(&brief) {
            Ok(text) => {
                if pipeline::brief_has_code_anchors(&text) {
                    (false, Some("anchors_present".to_string()))
                } else {
                    (true, None)
                }
            }
            Err(_) => (false, Some("brief_unreadable".to_string())),
        }
    };
    if auto_explore && !force_explore {
        crate::util::eprint_line(
            "[dg pipeline] 브리프에 파일·줄번호 앵커 없음 — 경량 explore 사전 탐색 자동 활성화(--skip-explore로 생략 가능)",
        );
    }

    let (state, action) = pipeline::init_pipeline(&PipelineInit {
        fork_id: fork_id.clone(),
        run_id: None,
        brief_path: brief.clone(),
        worktree_path: worktree.clone(),
        branch: branch.clone(),
        scope_glob: scope.clone(),
        max_reworks: max_reworks as u32,
        coder_model,
        verifier_model,
        with_explore: auto_explore,
        explore_model,
        explore_skip_reason,
    });

    let dir = state_dir(args);
    let state_file = match pipeline::save_state(&dir, &state) {
        Ok(p) => p,
        Err(e) => {
            emit(
                json,
                format!("[pipeline init] {fork_id} state 저장 실패: {e}"),
                &json!({
                    "action": "init",
                    "fork_id": fork_id,
                    "saved": false,
                    "errors": [e],
                }),
            );
            return Ok(1);
        }
    };
    mirror_pipeline_state_to_db(db_flag(args).as_deref(), &state);

    // 스코프 가드 — 브리프/워크트리 등 선언된 대상 경로가 도메인 밖이면 경고(비치명적).
    let mut targets = vec![brief.as_str()];
    if let Some(w) = &worktree {
        targets.push(w.as_str());
    }
    let scope_warnings = scope
        .as_deref()
        .map(|s| check_scope_glob(s, &targets))
        .unwrap_or_default();
    for w in &scope_warnings {
        crate::util::eprint_line(&format!("[dg pipeline] scope warning: {w}"));
    }

    emit(
        json,
        format!(
            "[pipeline init] {fork_id} → {} next={}",
            state.phase.as_str(),
            action.label()
        ),
        &json!({
            "action": "init",
            "fork_id": fork_id,
            "run_id": state.run_id,
            "phase": state.phase.as_str(),
            "state_file": state_file,
            "next_action": action,
            "scope_warnings": scope_warnings,
        }),
    );
    Ok(0)
}

fn parse_failure_class_flag(
    args: &ParsedArgs,
) -> Result<Option<VerificationFailureClass>, DgError> {
    match optional_flag(args, "failure-class") {
        Some(raw) => VerificationFailureClass::parse(&raw).map(Some).ok_or_else(|| {
            DgError::Usage(UsageError(format!(
                "invalid --failure-class \"{raw}\" (allowed: compile_error|type_error|lint_rule|test_fail|contract_break|scope_violation|spec_gap|env_flake|stale_verdict)"
            )))
        }),
        None => Ok(None),
    }
}

fn parse_redesign_artifact_file(path: &str) -> Result<HypothesisRedesignArtifact, DgError> {
    let raw = std::fs::read_to_string(path).map_err(|e| {
        DgError::Usage(UsageError(format!("--artifact-file 읽기 실패 {path}: {e}")))
    })?;
    serde_json::from_str(&raw).map_err(|e| {
        DgError::Usage(UsageError(format!(
            "--artifact-file JSON 파싱 실패 {path}: {e}"
        )))
    })
}

fn cmd_step(args: &ParsedArgs, json: bool) -> CmdResult {
    let fork_id = require_flag(args, "fork")?;
    let event_name = require_flag(args, "event")?;
    let dir = state_dir(args);
    let state = pipeline::load_state(&dir, &fork_id).map_err(|e| DgError::Usage(UsageError(e)))?;

    let head = optional_flag(args, "head");
    let reason = optional_flag(args, "reason");
    let mut verdict_errors: Vec<String> = Vec::new();
    let event = match event_name.as_str() {
        "explore-ok" => PipelineEvent::ExploreExited {
            exit_code: 0,
            context_map_path: optional_flag(args, "context-map")
                .or_else(|| Some(pipeline::default_context_map_path(&state.fork_id))),
            stalled: false,
        },
        "explore-fail" => PipelineEvent::ExploreExited {
            exit_code: 1,
            context_map_path: None,
            stalled: bool_flag(args, "stalled"),
        },
        "coder-ok" => PipelineEvent::CoderExited {
            exit_code: 0,
            head_sha: head.clone(),
            stalled: false,
        },
        "coder-fail" => PipelineEvent::CoderExited {
            exit_code: 1,
            head_sha: head.clone(),
            stalled: bool_flag(args, "stalled"),
        },
        "scope-fast-gate-ok" | "scope-fast-gate-fail" => {
            let passed = event_name == "scope-fast-gate-ok";
            let failure_class = parse_failure_class_flag(args)?;
            let evidence_bundle = match optional_flag(args, "bundle-file") {
                Some(bundle_file) => {
                    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
                    let rel = bundle_file.clone();
                    Some(evidence_bundle_ref_from_file(&cwd, &rel).map_err(|e| {
                        DgError::Usage(UsageError(format!("--bundle-file 검증 실패: {e}")))
                    })?)
                }
                None => None,
            };
            let fast_gate_status = if !passed {
                FastGateStatus::Failed
            } else if bool_flag(args, "skipped") {
                FastGateStatus::SkippedNotConfigured
            } else {
                FastGateStatus::Passed
            };
            let signature = optional_flag(args, "failure-signature").or_else(|| {
                failure_class.map(|class| {
                    canonical_signature_for(
                        class,
                        "scope_fast_gate",
                        reason.as_deref().unwrap_or("scope fast gate failure"),
                    )
                })
            });
            PipelineEvent::ScopeAndFastGateCompleted {
                passed,
                head_sha: head.clone(),
                fast_gate_status,
                evidence_bundle,
                failure_class,
                failure_signature: signature,
                summary: reason.clone(),
            }
        }
        "redesign-ok" | "redesign-fail" => {
            let passed = event_name == "redesign-ok";
            let artifact_path = optional_flag(args, "artifact-file");
            let artifact = if passed {
                artifact_path
                    .as_deref()
                    .map(parse_redesign_artifact_file)
                    .transpose()?
            } else {
                None
            };
            let max_changed_files = match optional_flag(args, "max-changed-files") {
                Some(raw) => Some(raw.parse::<usize>().map_err(|_| {
                    DgError::Usage(UsageError(format!("--max-changed-files must be an integer: {raw}")))
                })?),
                None => None,
            };
            PipelineEvent::HypothesisRedesignCompleted {
                passed,
                artifact_path,
                artifact,
                max_changed_files,
                reason: reason.clone(),
            }
        }
        "verdict" => {
            let vf = require_flag(args, "verdict-file")?;
            // fail-closed — 무효 verdict는 effective_decision=Human → 즉시 에스컬레이션.
            // HEAD 결속은 --head > 상태 파일의 head_sha 순으로 적용한다.
            let v = verdict::validate_verdict_file(
                Path::new(&vf),
                &ValidateVerdictOptions {
                    expected_fork_id: state.fork_id.clone(),
                    expected_head: head.clone().or_else(|| state.head_sha.clone()),
                },
            );
            let (decision, coupled_errors) = enforce_verdict_bundle_coupling(&v, &state);
            verdict_errors = coupled_errors;
            let (failure_class, failure_signature, failure_target) = verdict_failure_parts(&v);
            PipelineEvent::VerdictReceived {
                decision,
                verdict_path: vf,
                failure_class,
                failure_signature,
                failure_target,
            }
        }
        "g3-pass" => {
            let pr = match optional_flag(args, "pr") {
                Some(raw) => Some(raw.parse::<u64>().map_err(|_| {
                    DgError::Usage(UsageError(format!("--pr must be an integer: {raw}")))
                })?),
                None => None,
            };
            PipelineEvent::AdvisorG3Result {
                passed: true,
                pr_number: pr,
                reason: reason.clone(),
            }
        }
        "g3-fail" => PipelineEvent::AdvisorG3Result {
            passed: false,
            pr_number: None,
            reason: reason.clone(),
        },
        other => {
            return Err(DgError::Usage(UsageError(format!(
                "invalid --event \"{other}\" (allowed: explore-ok|explore-fail|coder-ok|coder-fail|scope-fast-gate-ok|scope-fast-gate-fail|redesign-ok|redesign-fail|verdict|g3-pass|g3-fail)"
            ))))
        }
    };

    let (next_state, action) = pipeline::advance_pipeline(state, event);
    let state_file = match pipeline::save_state(&dir, &next_state) {
        Ok(p) => p,
        Err(e) => {
            emit(
                json,
                format!("[pipeline step] {fork_id} state 저장 실패: {e}"),
                &json!({
                    "action": "step",
                    "fork_id": fork_id,
                    "saved": false,
                    "errors": [e],
                }),
            );
            return Ok(1);
        }
    };
    mirror_pipeline_state_to_db(db_flag(args).as_deref(), &next_state);

    // READY_PR 신호 — EmitReadyPr 액션일 때만 `READY_PR=<num> HEAD=<sha> G3=PASS`.
    let ready_pr_signal = match &action {
        PipelineAction::EmitReadyPr {
            pr_number,
            head_sha,
        } => Some(format!(
            "READY_PR={} HEAD={} G3=PASS",
            pr_number,
            head_sha.as_deref().unwrap_or("unknown")
        )),
        _ => None,
    };

    let mut human = format!(
        "[pipeline step] {fork_id} {event_name} → {} next={}",
        next_state.phase.as_str(),
        action.label()
    );
    if let PipelineAction::WakeSubleadEscalation { reason } = &action {
        human.push_str(&format!(" reason={reason}"));
    }
    if let Some(sig) = &ready_pr_signal {
        human.push_str(&format!("\n{sig}"));
    }

    emit(
        json,
        human,
        &json!({
            "action": "step",
            "fork_id": fork_id,
            "event": event_name,
            "phase": next_state.phase.as_str(),
            "attempt": next_state.attempt,
            "max_reworks": next_state.max_reworks,
            "state_file": state_file,
            "next_action": action,
            "ready_pr_signal": ready_pr_signal,
            "verdict_errors": verdict_errors,
            "escalation_reason": next_state.escalation_reason,
        }),
    );
    // Escalated 도달은 sublead 단발 기동 신호 — verdict fail-closed(exit 3)와 같은 계약.
    Ok(if next_state.phase == PipelinePhase::Escalated {
        3
    } else {
        0
    })
}

fn cmd_status(args: &ParsedArgs, json: bool) -> CmdResult {
    let fork_id = require_flag(args, "fork")?;
    let dir = state_dir(args);
    let state = pipeline::load_state(&dir, &fork_id).map_err(|e| DgError::Usage(UsageError(e)))?;

    emit(
        json,
        format!(
            "[pipeline] {fork_id} phase={} attempt={}/{} transitions={}",
            state.phase.as_str(),
            state.attempt,
            state.max_reworks,
            state.history.len()
        ),
        &json!({
            "action": "status",
            "state_file": pipeline::state_file_path(&dir, &state.run_id),
            "state": state,
        }),
    );
    Ok(0)
}

// ============================================================================
// `dg pipeline run` — 0토큰 결정적 파이프라인 자동 실행 러너
// ============================================================================
//
// `dg pipeline init`이 만든 상태 파일을 로드해, 현재 위상에 대응하는 결정적
// 액션을 `PipelineExecutor`에 위임해 `PipelineEvent`를 얻고 `advance_pipeline`으로
// 전이·영속화하는 루프를 돌린다. 전이 판정은 전부 `dgate_core::pipeline`에 있고
// 여기서는 스케줄링(워커 스폰·대기·결과 수집)만 한다 — 상태 전이 중복 구현 없음.
//
// 종료 코드: 0 = ReadyPr 완주 · 1 = 실행기/상태 파일 오류 · 2 = 사용법 오류 ·
// 3 = Escalated/Failed 도달(sublead 단발 기동 필요).

/// 러너 스텝 상한 기본값 — 무한 루프 방지.
pub const RUN_DEFAULT_MAX_STEPS: i64 = 20;
/// 워커 `dg wrap` 스톨·최대 시간(관측된 코더 스폰 계약과 동일 값).
const WRAP_STALL_MS: &str = "600000";
const WRAP_MAX_MS: &str = "1500000";
/// 경량 사전 탐색(explore) 워커는 빠르게 Context Pack만 뽑고 종료한다(최대 5분).
const EXPLORE_STALL_MS: &str = "180000";
const EXPLORE_MAX_MS: &str = "300000";
const EXPLORE_READ_LINES: &str = "240";
/// advisor 세션 화면 스캔 범위 — `[advisor:…]` 마커 검출용 `hc read` 꼬리 길이.
const ADVISOR_READ_LINES: &str = "200";

/// 파이프라인 실행 계약 — 결정적 액션 1건을 받아 상태머신 이벤트를 생산한다.
/// 출력/알림성 액션(`EmitReadyPr`·`WakeSubleadEscalation`·`None`)은 이벤트가
/// 없으므로 `Ok(None)`을 반환한다. 테스트는 Mock으로 전체 루프를 결정적 검증한다.
pub trait PipelineExecutor {
    fn execute(
        &mut self,
        action: &PipelineAction,
        state: &PipelineState,
    ) -> Result<Option<PipelineEvent>, String>;

    /// coder 기동 직전 HEAD — 크래시 재개 시 ScopeGate 비교 기준을 상태 파일에 영속화하기 위한 훅.
    /// Mock/테스트 실행기는 None을 반환해 추가 파일 쓰기를 유발하지 않는다.
    fn pre_coder_head(&self, state: &PipelineState) -> Option<String> {
        let _ = state;
        None
    }
}

/// 실제 실행기 설정 — hc/dg 실행 파일과 프로젝트 루트(verdict·gh 기준 디렉터리).
#[derive(Debug, Clone)]
pub struct ExecConfig {
    pub hc_bin: String,
    pub dg_bin: String,
    pub repo_dir: PathBuf,
}

impl ExecConfig {
    fn from_args(args: &ParsedArgs) -> Self {
        ExecConfig {
            // send.rs/reap.rs와 동일한 오버라이드 계약(HC_BIN).
            hc_bin: std::env::var("HC_BIN").unwrap_or_else(|_| "hc".to_string()),
            // 자기 자신(dg)을 백프랍·wrap 자식 명령으로 쓴다(dispatch.rs와 동일 패턴).
            dg_bin: std::env::current_exe()
                .map(|p| p.display().to_string())
                .unwrap_or_else(|_| "dg".to_string()),
            repo_dir: optional_flag(args, "repo")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(".")),
        }
    }
}

/// 워커 작업 디렉터리 — state.worktree_path 우선, 없으면 repo_dir.
fn worker_cwd(cfg: &ExecConfig, state: &PipelineState) -> PathBuf {
    state
        .worktree_path
        .as_ref()
        .map(PathBuf::from)
        .unwrap_or_else(|| cfg.repo_dir.clone())
}

/// hc `--name` 계약(`^[a-z0-9_-]{1,32}$`)으로 세션명을 만든다 —
/// 역할 접두 + fork + 재작업 번호(재스폰 시 신규 세션, 크래시 재개 시 동일 세션 재사용).
fn session_name(role: &str, fork_id: &str, attempt: Option<u32>) -> String {
    let mut n = format!("{role}-{fork_id}");
    if let Some(a) = attempt {
        n = format!("{n}-a{a}");
    }
    n.to_lowercase()
        .chars()
        .map(|c| {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .take(32)
        .collect()
}

/// `sh -c` 페이로드 안에 넣을 argv 단일 인용 부호 이스케이프.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

/// SHA-유사 토큰(7자 이상 hex)을 인과적 실패 대상에서 제거한다 — 매 시도 바뀌는
/// 커밋 해시 때문에 무관한 실패가 다른 서명으로 흩어지는 것을 막는다.
fn strip_sha_like_tokens(text: &str) -> String {
    text.split_whitespace()
        .filter(|token| {
            let trimmed = token.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            !(trimmed.len() >= 7 && trimmed.chars().all(|c| c.is_ascii_hexdigit()))
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn canonical_signature_for(
    class: VerificationFailureClass,
    check_id: &str,
    target: &str,
) -> String {
    canonical_failure_signature(class, check_id, &strip_sha_like_tokens(target))
}

/// verdict 문서 reason/첫 finding title을 인과적 실패 대상으로 정규화한다.
/// 절대 매 시도 동일한 verdict_path를 서명 입력으로 쓰지 않는다.
fn verdict_failure_parts(
    validation: &VerdictValidationResult,
) -> (
    Option<VerificationFailureClass>,
    Option<String>,
    Option<String>,
) {
    let Some(doc) = validation.document.as_ref() else {
        return (None, None, None);
    };
    let class = doc
        .failure_class
        .as_deref()
        .and_then(VerificationFailureClass::parse);
    let target = if !doc.reason.trim().is_empty() {
        doc.reason.clone()
    } else {
        doc.findings
            .first()
            .map(|f| f.title.clone())
            .filter(|t| !t.trim().is_empty())
            .unwrap_or_else(|| "unknown verifier failure".to_string())
    };
    let signature = class.map(|c| canonical_signature_for(c, "verifier", &target));
    (class, signature, Some(strip_sha_like_tokens(&target)))
}

/// 생성된 EvidenceBundle과 Verifier의 pass verdict를 exact-match로 결합한다.
/// `state.last_evidence_bundle`가 있는데 verdict가 그대로 참조하지 않으면 pass를
/// 절대 신뢰하지 않고 fail-closed Human으로 강제한다.
fn enforce_verdict_bundle_coupling(
    validation: &VerdictValidationResult,
    state: &PipelineState,
) -> (dgate_core::verdict::VerdictDecision, Vec<String>) {
    let mut errors = validation.errors.clone();
    let mut decision = validation.effective_decision;
    if validation.valid
        && decision == dgate_core::verdict::VerdictDecision::Pass
        && state.last_evidence_bundle.is_some()
    {
        let actual = validation
            .document
            .as_ref()
            .and_then(|doc| doc.evidence_bundle_ref.as_ref());
        if actual != state.last_evidence_bundle.as_ref() {
            decision = dgate_core::verdict::VerdictDecision::Human;
            errors.push(
                "evidence_bundle_ref가 생성된 last_evidence_bundle과 exact match하지 않습니다"
                    .to_string(),
            );
        }
    }
    (decision, errors)
}

fn json_string_field<'a>(
    obj: &'a serde_json::Map<String, Value>,
    camel: &str,
    snake: &str,
) -> Option<&'a str> {
    obj.get(camel)
        .or_else(|| obj.get(snake))
        .and_then(Value::as_str)
}

fn json_bool_field(obj: &serde_json::Map<String, Value>, camel: &str, snake: &str) -> Option<bool> {
    obj.get(camel)
        .or_else(|| obj.get(snake))
        .and_then(Value::as_bool)
}

/// EvidenceBundle JSON 파일을 읽어 참조를 계산한다. path는 verdict와 동일 저장소
/// 루트 기준 상대경로여야 하며 sha256은 실제 파일 바이트에서 재계산한다.
fn evidence_bundle_ref_from_file(
    repo_root: &Path,
    rel_path: &str,
) -> Result<EvidenceBundleRef, String> {
    if rel_path.trim().is_empty()
        || rel_path.starts_with('/')
        || rel_path.contains('\\')
        || rel_path.split('/').any(|seg| seg == "..")
    {
        return Err(format!(
            "evidence bundle path가 안전한 상대경로가 아닙니다: {rel_path}"
        ));
    }
    let path = repo_root.join(rel_path);
    let canonical_root = std::fs::canonicalize(repo_root)
        .map_err(|e| format!("repo root canonicalize 실패 {}: {e}", repo_root.display()))?;
    let canonical_path = std::fs::canonicalize(&path)
        .map_err(|e| format!("evidence bundle 파일 없음 {}: {e}", path.display()))?;
    if !canonical_path.starts_with(&canonical_root) {
        return Err("evidence bundle path가 저장소 루트를 탈출합니다".to_string());
    }
    let bytes = std::fs::read(&canonical_path).map_err(|e| {
        format!(
            "evidence bundle 읽기 실패 {}: {e}",
            canonical_path.display()
        )
    })?;
    let parsed: Value = serde_json::from_slice(&bytes)
        .map_err(|e| format!("evidence bundle JSON 파싱 실패: {e}"))?;
    let obj = parsed
        .as_object()
        .ok_or_else(|| "evidence bundle이 JSON 객체가 아닙니다".to_string())?;
    let schema = obj
        .get("schemaVersion")
        .or_else(|| obj.get("schema_version"))
        .and_then(Value::as_i64);
    if schema != Some(1) {
        return Err("evidence bundle schemaVersion이 1이 아닙니다".to_string());
    }
    let verdict_status = json_string_field(obj, "verdict", "verdict").unwrap_or("");
    let clean = json_bool_field(obj, "workingTreeClean", "working_tree_clean") == Some(true);
    if verdict_status != "pass" || !clean {
        return Err(format!(
            "evidence bundle이 pass/clean이 아닙니다(verdict={verdict_status}, clean={clean})"
        ));
    }
    let head_sha = json_string_field(obj, "headSha", "head_sha")
        .ok_or_else(|| "evidence bundle headSha 누락".to_string())?;
    let diff_fingerprint = json_string_field(obj, "diffFingerprint", "diff_fingerprint")
        .ok_or_else(|| "evidence bundle diffFingerprint 누락".to_string())?;
    Ok(EvidenceBundleRef {
        path: rel_path.to_string(),
        sha256: dgate_core::hook::sha256_hex(&bytes),
        head_sha: head_sha.to_string(),
        diff_fingerprint: diff_fingerprint.to_string(),
    })
}

/// 현재 위상 → 실행할 결정적 액션 재구성.
/// `rework_pending`은 마지막 전이의 액션 라벨로 `dg backprop` 경유 여부를 복원한다
/// (전이 시 이미 계산된 액션을 재실행하는 것이지 새 판정이 아님 — 0토큰).
fn action_for_phase(state: &PipelineState) -> Result<PipelineAction, String> {
    match state.phase {
        PipelinePhase::ExploreRunning => Ok(PipelineAction::SpawnExplore {
            fork_id: state.fork_id.clone(),
            context_map_path: state
                .context_map_path
                .clone()
                .unwrap_or_else(|| pipeline::default_context_map_path(&state.fork_id)),
            explore_model: state.explore_model.clone(),
        }),
        PipelinePhase::Init | PipelinePhase::CoderRunning | PipelinePhase::ReworkPending => {
            let last = state
                .history
                .last()
                .map(|t| t.action.as_str())
                .unwrap_or_default();
            if state.phase == PipelinePhase::ReworkPending && last == "backprop_and_respawn_coder" {
                let verdict_path = state.last_verdict_path.clone().ok_or_else(|| {
                    "rework_pending(backprop)인데 last_verdict_path 없음".to_string()
                })?;
                Ok(PipelineAction::BackpropAndRespawnCoder {
                    fork_id: state.fork_id.clone(),
                    verdict_path,
                    attempt: state.attempt,
                })
            } else {
                Ok(PipelineAction::SpawnCoder {
                    attempt: state.attempt,
                    feedback: None,
                })
            }
        }
        PipelinePhase::ScopeAndFastGateRunning => Ok(PipelineAction::RunScopeAndFastGate {
            fork_id: state.fork_id.clone(),
            attempt: state.attempt,
        }),
        PipelinePhase::VerifierRunning => Ok(PipelineAction::SpawnVerifier {
            fork_id: state.fork_id.clone(),
            head_sha: state.head_sha.clone(),
            verifier_model: state.verifier_model.clone(),
        }),
        PipelinePhase::HypothesisRedesignRunning => Ok(PipelineAction::SpawnHypothesisRedesign {
            fork_id: state.fork_id.clone(),
            attempt: state.attempt,
            failure_signature: state.last_failure_signature.clone().unwrap_or_else(|| {
                canonical_signature_for(
                    state
                        .last_failure_class
                        .unwrap_or(VerificationFailureClass::TestFail),
                    "recovery",
                    "unknown verification failure",
                )
            }),
            failure_class: state
                .last_failure_class
                .unwrap_or(VerificationFailureClass::TestFail),
            evidence_bundle_path: state
                .last_evidence_bundle
                .as_ref()
                .map(|bundle| bundle.path.clone()),
            summary: None,
        }),
        PipelinePhase::AdvisorG3Running => Ok(PipelineAction::SpawnAdvisorG3 {
            fork_id: state.fork_id.clone(),
            head_sha: state.head_sha.clone(),
            verdict_path: state.last_verdict_path.clone().unwrap_or_default(),
        }),
        terminal => Err(format!(
            "terminal phase {} — 실행할 액션 없음",
            terminal.as_str()
        )),
    }
}

// ---------- 워커 프롬프트·argv (dry-run 계획과 실제 실행이 같은 빌더를 공유) ----------

fn explore_prompt(state: &PipelineState) -> String {
    format!(
        "읽기전용 사전 탐색(Context Pack 생성) — 브리프 {brief}의 요구사항을 구현하기 전에 \
         중량 코더가 불필요한 전체 레포 탐색을 하지 않도록 아래 4가지만 간결한 Markdown으로 출력하라 \
         (파일 수정·커밋 절대 금지): \
         1) ## Target Anchors: 수정할 파일 경로와 정확한 줄번호 범위(`path:start-end`) 및 핵심 함수·컴포넌트명, \
         2) ## Related Tests: 기존 테스트 파일 경로와 실행 명령, \
         3) ## Constraints & Edge Cases: 놓치기 쉬운 타입·상태·호출부 제약, \
         4) ## Minimal Plan: 3~5줄 구현 순서 요약.",
        brief = state.brief_path,
    )
}

/// 경량 읽기전용 사전 탐색 워커 내부 argv — 로스터 `explore` 슬롯(기본 pi read-only)을 쓰되
/// `--tools read,grep,find,ls --exclude-tools edit,write`로 쓰기를 물리 차단한다.
fn explore_inner_argv(cfg: &ExecConfig, state: &PipelineState) -> Vec<String> {
    let prompt = explore_prompt(state);
    let loaded = roster::load_roster_config_quiet(None, Some(&cfg.repo_dir));
    let (_name, profile, _fb) =
        roster::resolve_roster_profile(&loaded.config, &loaded.config.default_profile);
    let explore_spec = profile.roles.get(&roster::RoleSlot::Explore);
    let model = state
        .explore_model
        .clone()
        .or_else(|| explore_spec.and_then(|s| s.model.clone()));
    let provider = explore_spec
        .and_then(|s| s.provider.clone())
        .filter(|p| !p.trim().is_empty());
    let mut a = vec![roster::resolve_worker_bin(roster::WorkerCliKind::Pi, None)];
    if let Some(p) = provider {
        a.push("--provider".to_string());
        a.push(p);
    }
    if let Some(m) = model.filter(|m| !m.trim().is_empty()) {
        a.push("--model".to_string());
        a.push(m);
    }
    a.extend(
        [
            "--tools",
            "read,grep,find,ls",
            "--exclude-tools",
            "edit,write",
            "--no-session",
            "--no-extensions",
            "--no-mcp",
            "--no-skills",
            "-p",
        ]
        .iter()
        .map(|s| s.to_string()),
    );
    a.push(prompt);
    a
}

fn coder_prompt(
    state: &PipelineState,
    attempt: u32,
    feedback: Option<&str>,
    verdict_path: Option<&str>,
) -> String {
    let mut p = format!(
        "브리프 파일 {} 를 읽고 Standards/Spec/Merge Danger을 모두 준수해 구현한 뒤 \
         이 워크트리 브랜치에 로컬 git commit까지 완료하라(git push·gh pr create·merge는 금지). \
         완료 시 변경 요약을 최종 메시지로 출력하라",
        state.brief_path
    );
    if let Some(cm) = state
        .context_map_path
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        p.push_str(&format!(
            " — 사전 탐색 Context Pack({cm})을 먼저 읽고 기록된 파일·줄번호 앵커부터 바로 구현에 착수하라(불필요한 전체 레포 재탐색 금지)"
        ));
    }
    if let Some(vp) = verdict_path {
        p.push_str(&format!(
            " — 이전 검증 verdict {vp} 의 finding을 모두 해소하라"
        ));
    }
    if let Some(fb) = feedback.filter(|f| !f.trim().is_empty()) {
        p.push_str(&format!(" — 재작업 사유: {fb}"));
        if fb.starts_with("hypothesis redesign:") {
            p.push_str(
                " — 위 feedback은 AdvisorG2 가설 재설계다. rejected approach를 반복하지 말고                  new approach와 허용 files 목록을 최우선으로 적용하라",
            );
        }
    }
    if let Some(bundle) = state.last_evidence_bundle.as_ref() {
        p.push_str(&format!(
            " — 생성된 EvidenceBundle {} (sha256 {}, head_sha {}, diff_fingerprint {})의 증빙 범위를 참조하고              무관한 파일로 변경을 확대하지 마라",
            bundle.path, bundle.sha256, bundle.head_sha, bundle.diff_fingerprint
        ));
    }
    if attempt > 0 {
        p.push_str(&format!(" (rework #{attempt})"));
    }
    p
}

/// 코더 내부 argv — spec 계약: `devin --permission-mode dangerous
/// --respect-workspace-trust false -p <prompt>`.
fn coder_inner_argv(
    state: &PipelineState,
    attempt: u32,
    feedback: Option<&str>,
    verdict_path: Option<&str>,
) -> Vec<String> {
    let mut a = vec![
        roster::resolve_worker_bin(roster::WorkerCliKind::Devin, None),
        "--permission-mode".to_string(),
        "dangerous".to_string(),
        "--respect-workspace-trust".to_string(),
        "false".to_string(),
    ];
    if !state.coder_model.is_empty() {
        a.push("--model".to_string());
        a.push(state.coder_model.clone());
    }
    a.push("-p".to_string());
    a.push(coder_prompt(state, attempt, feedback, verdict_path));
    a
}

fn verifier_prompt(state: &PipelineState, verdict_path: &Path) -> String {
    let head = state.head_sha.as_deref().unwrap_or("현재 HEAD");
    let mut prompt = format!(
        "fork {fk} 구현(HEAD {head})을 브리프 {brief}의 Standards/Spec 두 축과 Merge Danger으로 \
         검증하라. verdict JSON(schema_version 1, fork_id \"{fk}\", target_head \"{head}\", \
         decision pass|rework|fail|human, reason, findings, merge_danger)을 {vp} 에 기록하라 \
         (디렉터리가 없으면 생성). 엄격 스키마: findings[].severity는 반드시 P0|P1|P2|info 4종만 \
         사용(low/medium/high 금지), merge_danger는 {{\"door\":\"one-way|two-way\",\"blast_radius\":\"<=500자\"}} 형식 준수",
        fk = state.fork_id,
        head = head,
        brief = state.brief_path,
        vp = verdict_path.display(),
    );
    if let Some(bundle) = state.last_evidence_bundle.as_ref() {
        prompt.push_str(&format!(
            ". 로컬 fast gate가 생성한 EvidenceBundle {path}를 반드시 읽어 검증하고, pass 판정이라면 \
             verdict JSON의 evidence_bundle_ref에 다음 값을 sha256까지 정확히 복사하라: \
             {{\"path\":\"{path}\",\"sha256\":\"{sha}\",\"head_sha\":\"{head_sha}\",\"diff_fingerprint\":\"{fp}\"}}. \
             다른 번들이나 한 글자라도 다른 sha256을 참조한 pass는 무효다",
            path = bundle.path,
            sha = bundle.sha256,
            head_sha = bundle.head_sha,
            fp = bundle.diff_fingerprint,
        ));
    }
    prompt
}

/// 검증자 내부 argv — spec 계약: `pi [--provider <roster_provider>] --model <verifier_model>
/// --no-session --no-extensions --no-mcp --no-skills --mode json -p <prompt>`
/// (`pi`는 `--no-approve` 미지원, `--mode json` 스트리밍으로 무출력 stall 오탐 방지).
/// HARNESS-D1: 로스터 검증 슬롯이 Claude/Codex로 설정되면 `build_worker_command`로
/// 조립하고 클린룸 플래그를 주입한다. 기본 Pi 경로는 기존 argv를 비트 단위로
/// 유지한다(Pi 클린룸 플래그는 이미 전부 포함 — 주입 결과 불변).
fn verifier_inner_argv(
    cfg: &ExecConfig,
    state: &PipelineState,
    verdict_path: &Path,
) -> Vec<String> {
    let prompt = verifier_prompt(state, verdict_path);
    let loaded = roster::load_roster_config_quiet(None, Some(&cfg.repo_dir));
    let (_name, profile, _fb) =
        roster::resolve_roster_profile(&loaded.config, &loaded.config.default_profile);
    let spec = profile.roles.get(&roster::RoleSlot::Verifier);
    match spec.map(|s| s.cli) {
        Some(c @ (roster::WorkerCliKind::Claude | roster::WorkerCliKind::Codex)) => {
            // 로스터 오버라이드 — 검증 슬롯의 cli 종류를 존중한다
            let argv = roster::build_worker_command(
                spec.expect("checked above"),
                &roster::BuildWorkerCommandOptions {
                    prompt: &prompt,
                    role_brief_path: None,
                    interactive: false,
                },
            );
            apply_clean_room_flags(c, "verifier", argv)
        }
        _ => {
            // 기본 Pi 계약(프로바이더는 검증 슬롯 설정 우선) — dry-run 출력 불변
            let provider = spec
                .and_then(|s| s.provider.clone())
                .filter(|p| !p.trim().is_empty());
            let mut a = vec![roster::resolve_worker_bin(roster::WorkerCliKind::Pi, None)];
            if let Some(p) = provider {
                a.push("--provider".to_string());
                a.push(p);
            }
            if !state.verifier_model.is_empty() {
                a.push("--model".to_string());
                a.push(state.verifier_model.clone());
            }
            a.extend(
                [
                    "--no-session",
                    "--no-extensions",
                    "--no-mcp",
                    "--no-skills",
                    "--mode",
                    "json",
                    "-p",
                ]
                .iter()
                .map(|s| s.to_string()),
            );
            a.push(prompt);
            apply_clean_room_flags(roster::WorkerCliKind::Pi, "verifier", a)
        }
    }
}

fn advisor_prompt(state: &PipelineState) -> String {
    let head = state.head_sha.as_deref().unwrap_or("현재 HEAD");
    let vp = state.last_verdict_path.as_deref().unwrap_or("(없음)");
    format!(
        "G3 자문 — fork {fk} 구현(HEAD {head}, verdict {vp})을 브리프 {brief}의 Merge Danger 기준 \
         최종 머지 관문으로 검토하라. 판정은 마커 하나만 출력하라: [advisor:pass] 또는 \
         [advisor:challenge:<이유>]",
        fk = state.fork_id,
        head = head,
        vp = vp,
        brief = state.brief_path,
    )
}

/// G3 자문 내부 argv — 로스터 advisor 슬롯(SKILL.md "로스터 advisor 모델")을 쓰고,
/// 슬롯이 없으면 기본 `pi` 폴백으로 내린다. HARNESS-D1: 어느 경로든 클린룸 플래그
/// (Pi는 `--no-skills` 포함, Claude는 도구 차단, Codex는 read-only+문서 0바이트)를
/// 트레일링 프롬프트 앞에 주입한다.
fn advisor_inner_argv_with_prompt(cfg: &ExecConfig, prompt: String) -> Vec<String> {
    let loaded = roster::load_roster_config_quiet(None, Some(&cfg.repo_dir));
    let (_name, profile, _fb) =
        roster::resolve_roster_profile(&loaded.config, &loaded.config.default_profile);
    match profile.roles.get(&roster::RoleSlot::Advisor) {
        Some(spec) => {
            let cli = spec.cli;
            let argv = roster::build_worker_command(
                spec,
                &roster::BuildWorkerCommandOptions {
                    prompt: &prompt,
                    role_brief_path: None,
                    interactive: false,
                },
            );
            apply_clean_room_flags(cli, "advisor", argv)
        }
        None => {
            // pi 폴백 — 클린룸 주입이 `--no-skills` 누락을 프롬프트 앞에 채운다
            let a = vec![
                roster::resolve_worker_bin(roster::WorkerCliKind::Pi, None),
                "--no-session".to_string(),
                "--no-extensions".to_string(),
                "--no-mcp".to_string(),
                "-p".to_string(),
                prompt,
            ];
            apply_clean_room_flags(roster::WorkerCliKind::Pi, "advisor", a)
        }
    }
}

fn advisor_inner_argv(cfg: &ExecConfig, state: &PipelineState) -> Vec<String> {
    advisor_inner_argv_with_prompt(cfg, advisor_prompt(state))
}

// ---------- 클린룸 리뷰어 격리 (HARNESS-D1) ----------

/// argv[0]이 pi 워커인지 판정 — 바이너리명 기준(Windows pi.exe도 커버).
fn argv_uses_pi(inner: &[String]) -> bool {
    inner
        .first()
        .map(|b| {
            let base = b.rsplit(['/', '\\']).next().unwrap_or(b);
            let base = base.strip_suffix(".exe").unwrap_or(base);
            base.eq_ignore_ascii_case("pi")
        })
        .unwrap_or(false)
}

/// argv[0]이 codex 워커인지 판정 — 바이너리명 기준.
fn argv_uses_codex(inner: &[String]) -> bool {
    inner
        .first()
        .map(|b| {
            let base = b.rsplit(['/', '\\']).next().unwrap_or(b);
            let base = base.strip_suffix(".exe").unwrap_or(base);
            base.eq_ignore_ascii_case("codex")
        })
        .unwrap_or(false)
}

/// codex 설정 파일 경로 — `codex_home` 우선, 없으면 HOME/USERPROFILE의 `.codex/config.toml`
/// (`dirs` 크레이트 없이 std env만 사용 — 의존성 0 추가 계약).
fn codex_config_path(codex_home: Option<&Path>) -> Result<PathBuf, String> {
    match codex_home {
        Some(h) => Ok(h.join("config.toml")),
        None => {
            let home = std::env::var_os("HOME")
                .or_else(|| std::env::var_os("USERPROFILE"))
                .ok_or_else(|| {
                    "[Guard] codex_route_guard: HOME/USERPROFILE 환경변수를 확인할 수 없음"
                        .to_string()
                })?;
            Ok(Path::new(&home).join(".codex").join("config.toml"))
        }
    }
}

/// codex 라우팅 가드(순수 판정 + 파일 읽기) — `--ignore-user-config`를 켜도 기본 엔드포인트
/// 재라우팅이 조용히 일어나지 않게 사용자 설정을 사전 검증한다:
/// - 파일 부재 → 통과(기본 openai 라우팅)
/// - 파일이 있는데 읽기 실패 → **fail-closed Err**
/// - `model_provider != "openai"`·`[model_providers.*]`·`openai_base_url`·`chatgpt_base_url`
///   선언 → **fail-closed Err**(리뷰된 코드가 게이트웨이/프록시 아닌 다른 곳으로 새지 않게)
pub fn codex_route_guard(codex_home: Option<&Path>) -> Result<(), String> {
    let config_path = codex_config_path(codex_home)?;
    if !config_path.exists() {
        return Ok(());
    }
    let raw = std::fs::read_to_string(&config_path).map_err(|e| {
        format!(
            "[Guard] codex_route_guard: {} 읽기 실패 — 라우팅 검증 불가: {e}",
            config_path.display()
        )
    })?;
    for raw_line in raw.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue; // 주석·빈 줄 무시
        }
        if line.starts_with('[') && line.contains("model_providers") {
            return Err(format!(
                "[Guard] codex_route_guard: {} 이(가) 커스텀 model_providers 섹션을 선언 — 검증 워커 경로가 재라우팅될 수 있음",
                config_path.display()
            ));
        }
        if let Some((key, val)) = line.split_once('=') {
            let key = key.trim();
            let val = val.trim().trim_matches('"').trim_matches('\'');
            if key == "model_provider" && val != "openai" {
                return Err(
                    "[Guard] codex_route_guard: model_provider가 openai가 아님 — 검증 워커가 설정된 게이트웨이로 라우팅됨".to_string(),
                );
            }
            if key == "openai_base_url" || key == "chatgpt_base_url" {
                return Err(format!(
                    "[Guard] codex_route_guard: {key} 선언 — 검증 워커 엔드포인트가 재정의됨"
                ));
            }
        }
    }
    Ok(())
}

/// 클린룸 격리 플래그가 argv에 이미 있는지 — 값 짝 플래그는 (플래그, 값) 인접 쌍으로 확인.
fn clean_room_pair_present(argv: &[String], flag: &str, value: &str) -> bool {
    argv.windows(2).any(|w| w[0] == flag && w[1] == value)
}

/// 클린룸 플래그 주입 — 프롬프트는 항상 argv의 **마지막 위치 인자**(또는 `-p`·`--print`
/// 직후)이므로 누락 플래그를 트레일링 프롬프트 **앞에** 삽입한다(프롬프트 뒤에 붙으면
/// 워커가 프롬프트 일부로 오독한다). 이미 있는 플래그는 중복 없이 스킵한다.
/// - Pi: `--no-session --no-extensions --no-mcp --no-skills`
/// - Claude: `--setting-sources user`(절대 `--bare` 아님) + advisor는 도구 차단 목록
/// - Codex: `-s read-only -c project_doc_max_bytes=0 --ignore-user-config`
///
/// HARNESS-D1 R2(P1-2): 값 짝 플래그(`-s read-only`·`-c project_doc_max_bytes=0`·
/// `--setting-sources user`·`--disallowedTools <list>`)는 항상 (플래그, 값) **두 개의
/// 독립 argv 요소**로 삽입한다 — `-c project_doc_max_bytes=0`처럼 스페이스로 접착된
/// 단일 토큰은 워커 CLI가 `-c` 값을 인식하지 못해 클린룸 계약이 무력화된다.
pub fn apply_clean_room_flags(
    cli: roster::WorkerCliKind,
    role: &str,
    argv: Vec<String>,
) -> Vec<String> {
    // 삽입 위치 — 마지막 `-p`/`--print` 앞(프롬프트 플래그 계약), 그게 없으면
    // 트레일링 위치 인자(= 프롬프트) 앞, 둘 다 없으면 맨 뒤에 붙인다.
    let insert_at = match argv.iter().rposition(|a| a == "-p" || a == "--print") {
        Some(p) => p,
        None => match argv.last() {
            Some(last) if !last.starts_with('-') => argv.len() - 1,
            _ => argv.len(),
        },
    };
    let to_insert: Vec<String> = {
        let mut out: Vec<String> = Vec::new();
        let push_single = |tok: &str, out: &mut Vec<String>| {
            if !argv.iter().any(|a| a == tok) {
                out.push(tok.to_string());
            }
        };
        let push_pair = |flag: &str, value: &str, out: &mut Vec<String>| {
            if !clean_room_pair_present(&argv, flag, value) {
                out.push(flag.to_string());
                out.push(value.to_string());
            }
        };
        match cli {
            roster::WorkerCliKind::Pi => {
                for tok in ["--no-session", "--no-extensions", "--no-mcp", "--no-skills"] {
                    push_single(tok, &mut out);
                }
            }
            roster::WorkerCliKind::Claude => {
                push_pair("--setting-sources", "user", &mut out);
                if role == "advisor" {
                    push_pair(
                        "--disallowedTools",
                        "Bash,Write,Edit,NotebookEdit,WebFetch,WebSearch",
                        &mut out,
                    );
                }
            }
            roster::WorkerCliKind::Codex => {
                push_pair("-s", "read-only", &mut out);
                push_pair("-c", "project_doc_max_bytes=0", &mut out);
                push_single("--ignore-user-config", &mut out);
            }
            _ => {}
        }
        out
    };
    let mut out = argv;
    for (i, tok) in to_insert.into_iter().enumerate() {
        out.insert(insert_at + i, tok);
    }
    out
}

/// `cmd /C` 라인에서 셸 메타문자를 보호하는 이스케이프 — 공백·인용을 포함하는
/// 인자는 Rust가 `"…"`로 감싸며 그 인용이 cmd를 그대로 통과해 자식 argv를 묶어
/// 주므로 그대로 두고, 공백·인용이 없는 인자의 `&|<>`·`^`만 `^`로 이스케이프한다
/// (Windows 실측: bare `a&b`는 명령 분리되고 `a^&b`는 리터럴로 도달). `%`는
/// cmd에서 신뢰성 있게 이스케이프할 수 없어 건드리지 않는다(희귀 잔여 엣지).
fn cmd_escape_token(s: &str) -> String {
    if s.is_empty() || s.chars().any(|c| c.is_whitespace() || c == '"') {
        return s.to_string();
    }
    s.chars()
        .flat_map(|c| {
            if "&|<>^".contains(c) {
                vec!['^', c]
            } else {
                vec![c]
            }
        })
        .collect()
}

/// `dg wrap --` 뒤에 넘길 OS별 워커 스폰 argv (순수 — macOS에서도 양 분기 단위 검증).
/// Unix: 기존 계약 그대로 `sh -c 'exec env HERDR_ROLE=<role> HERDR_DELEGATE_MODE=hc
/// <inner…> </dev/null'`. Windows: `sh`/`env`/`/dev/null`이 없으므로
/// `cmd /C set HERDR_ROLE=<role>&& set HERDR_DELEGATE_MODE=hc&& <inner> < NUL` —
/// `dg wrap`에 `--env`가 없어 `set`으로 env를 심고 `< NUL`로 stdin을 닫아
/// 워커의 stdin 대기(SIGTTIN 유사 정지)를 차단한다.
/// HARNESS-D1 리뷰어 격리(역할별, verifier/advisor/explore에만 적용):
/// - advisor·explore는 `HERDR_READONLY=1`(검증자는 verdict 파일을 써야 하므로 **절대 금지**)
/// - pi 워커면 `PI_CODING_AGENT_DIR=…/.pi/agent-verify` 유지
/// - 부모 세션 중첩·프록시 변수(CLAUDECODE·OPENAI_BASE_URL) 스크럽 — 리뷰 대상
///   코드와 무관한 상위 계층 환경을 물려받지 않게 한다(coder는 기존 계약 그대로).
///
/// 각 토큰을 별도 argv 요소로 넘기는 이유: 단일 스크립트 문자열에 손수 넣은 `"`는
/// Rust가 `\"`로 재인용해 cmd의 프로그램 해석·공백 인자 묶기가 깨진다(Windows 실측).
/// `set VAR=v&&`는 `&&` 앞 공백이 값에 섞이는 것을 막기 위해 반드시 한 토큰이다.
fn wrap_inner_command(is_windows: bool, role: &str, inner: &[String]) -> Vec<String> {
    // 리뷰어 계열 역할만 격리 스크럽 — coder는 기존 계약 불변
    let reviewer = matches!(role, "verifier" | "advisor" | "explore");
    // verifier는 .herdr/verify/<fork>-verdict.json을 써야 한다 — HERDR_READONLY 금지
    let readonly = role == "advisor" || role == "explore";
    let pi_worker = argv_uses_pi(inner);
    let pi_agent_dir = reviewer && pi_worker;
    if is_windows {
        let mut argv = vec![
            "cmd".to_string(),
            "/C".to_string(),
            "set".to_string(),
            format!("HERDR_ROLE={role}&&"),
            "set".to_string(),
            "HERDR_DELEGATE_MODE=hc&&".to_string(),
        ];
        if readonly {
            argv.push("set".to_string());
            argv.push("HERDR_READONLY=1&&".to_string());
        }
        if pi_agent_dir {
            argv.push("set".to_string());
            argv.push(r"PI_CODING_AGENT_DIR=%USERPROFILE%\.pi\agent-verify&&".to_string());
        }
        if reviewer {
            // cmd의 `set VAR=`(빈 값)는 변수 제거 — 부모 중첩·프록시 변수를 끊는다
            for var in ["CLAUDECODE", "OPENAI_BASE_URL"] {
                argv.push("set".to_string());
                argv.push(format!("{var}=&&"));
            }
        }
        argv.extend(inner.iter().map(|a| cmd_escape_token(a)));
        argv.push("<".to_string());
        argv.push("NUL".to_string());
        argv
    } else {
        let mut env_assign = String::new();
        if readonly {
            env_assign.push_str(" HERDR_READONLY=1");
        }
        if pi_agent_dir {
            env_assign.push_str(
                r#" PI_CODING_AGENT_DIR="${PI_CODING_AGENT_DIR:-$HOME/.pi/agent-verify}""#,
            );
        }
        let scrub = if reviewer {
            " -u CLAUDECODE -u OPENAI_BASE_URL"
        } else {
            ""
        };
        vec![
            "sh".to_string(),
            "-c".to_string(),
            format!(
                "exec env{scrub} HERDR_ROLE={role} HERDR_DELEGATE_MODE=hc{env_assign} {} </dev/null",
                inner
                    .iter()
                    .map(|a| sh_quote(a))
                    .collect::<Vec<_>>()
                    .join(" ")
            ),
        ]
    }
}

/// `dg wrap … -- <OS별 워커 스폰 argv>` — 관측된 코더 스폰 계약(`hc get t30f`)과 같은 형태.
/// 자식 스텝 워커(explore·rework coder·verifier·advisor)는 `--parent-fork <root>`로 루트 fork에 결속한다.
#[allow(clippy::too_many_arguments)]
fn wrap_spawn_argv(
    cfg: &ExecConfig,
    sess: &str,
    role: &str,
    tool_class: &str,
    fork_id: Option<&str>,
    parent_fork_id: Option<&str>,
    require_artifact: Option<&Path>,
    inner: &[String],
) -> Vec<String> {
    let mut argv = vec![
        cfg.dg_bin.clone(),
        "wrap".to_string(),
        "--route".to_string(),
        "file_select".to_string(),
        "--tool-class".to_string(),
        tool_class.to_string(),
        "--role".to_string(),
        role.to_string(),
        "--label".to_string(),
        sess.to_string(),
    ];
    if let Some(fk) = fork_id {
        argv.push("--fork".to_string());
        argv.push(fk.to_string());
    }
    if let Some(pf) = parent_fork_id {
        argv.push("--parent-fork".to_string());
        argv.push(pf.to_string());
    }
    argv.extend([
        "--project".to_string(),
        cfg.repo_dir.display().to_string(),
        "--stall-ms".to_string(),
        WRAP_STALL_MS.to_string(),
        "--max-ms".to_string(),
        WRAP_MAX_MS.to_string(),
    ]);
    if let Some(art) = require_artifact {
        argv.push("--require-artifact".to_string());
        argv.push(art.display().to_string());
    }
    argv.push("--".to_string());
    argv.extend(wrap_inner_command(cfg!(windows), role, inner));
    argv
}

/// `hc run --bg --name <sess> --cwd <dir> -- <worker argv…>` 전체 argv.
fn hc_run_argv(cfg: &ExecConfig, sess: &str, cwd: &Path, worker_argv: &[String]) -> Vec<String> {
    let mut a = vec![
        cfg.hc_bin.clone(),
        "run".to_string(),
        "--bg".to_string(),
        "--name".to_string(),
        sess.to_string(),
        "--cwd".to_string(),
        cwd.display().to_string(),
        "--".to_string(),
    ];
    a.extend(worker_argv.iter().cloned());
    a
}

fn coder_commands(
    cfg: &ExecConfig,
    state: &PipelineState,
    attempt: u32,
    feedback: Option<&str>,
    verdict_path: Option<&str>,
) -> Vec<Vec<String>> {
    let sess = session_name("coder", &state.fork_id, Some(attempt));
    let cwd = worker_cwd(cfg, state);
    let inner = coder_inner_argv(state, attempt, feedback, verdict_path);
    // attempt 0만 파이프라인 루트 fork에 결속하고, rework(attempt>0)는 이미 닫힌 루트 fork
    // 재사용 오류(`fork not open`)를 막기 위해 새 스텝 fork를 자동 발급하되 `--parent-fork`로 연결한다.
    let step_fork = (attempt == 0).then_some(state.fork_id.as_str());
    let parent_fork = (attempt > 0).then_some(state.fork_id.as_str());
    let spawn = wrap_spawn_argv(
        cfg,
        &sess,
        "coder",
        "file_edit",
        step_fork,
        parent_fork,
        None,
        &inner,
    );
    vec![
        hc_run_argv(cfg, &sess, &cwd, &spawn),
        vec![
            cfg.hc_bin.clone(),
            "wait".to_string(),
            sess.clone(),
            "--json".to_string(),
        ],
        vec![
            cfg.hc_bin.clone(),
            "get".to_string(),
            sess.clone(),
            "--json".to_string(),
        ],
        vec![
            "git".to_string(),
            "-C".to_string(),
            cwd.display().to_string(),
            "rev-parse".to_string(),
            "HEAD".to_string(),
        ],
        vec![cfg.hc_bin.clone(), "rm".to_string(), sess],
    ]
}

/// dry-run·실행 공용 커맨드 빌더 — 액션을 외부 명령 argv 리스트로 펼친다(순수, 실행 없음).
/// 실제 실행기는 이 목록과 동일한 명령을 돌린다(dry-run 출력 = 실제 실행 명령).
fn plan_commands(
    action: &PipelineAction,
    state: &PipelineState,
    cfg: &ExecConfig,
) -> Vec<Vec<String>> {
    let cwd = worker_cwd(cfg, state);
    match action {
        PipelineAction::SpawnExplore { fork_id, .. } => {
            let sess = session_name("explore", fork_id, None);
            let inner = explore_inner_argv(cfg, state);
            let mut spawn = wrap_spawn_argv(
                cfg,
                &sess,
                "explore",
                "file_read",
                None,
                Some(state.fork_id.as_str()),
                None,
                &inner,
            );
            for i in 0..spawn.len().saturating_sub(1) {
                if spawn[i] == "--stall-ms" {
                    spawn[i + 1] = EXPLORE_STALL_MS.to_string();
                } else if spawn[i] == "--max-ms" {
                    spawn[i + 1] = EXPLORE_MAX_MS.to_string();
                }
            }
            vec![
                hc_run_argv(cfg, &sess, &cwd, &spawn),
                vec![
                    cfg.hc_bin.clone(),
                    "wait".to_string(),
                    sess.clone(),
                    "--json".to_string(),
                ],
                vec![
                    cfg.hc_bin.clone(),
                    "read".to_string(),
                    sess.clone(),
                    "--lines".to_string(),
                    EXPLORE_READ_LINES.to_string(),
                ],
                vec![cfg.hc_bin.clone(), "rm".to_string(), sess],
            ]
        }
        PipelineAction::SpawnCoder { attempt, feedback } => {
            coder_commands(cfg, state, *attempt, feedback.as_deref(), None)
        }
        PipelineAction::BackpropAndRespawnCoder {
            fork_id,
            verdict_path,
            attempt,
        } => {
            let mut bp = vec![
                cfg.dg_bin.clone(),
                "backprop".to_string(),
                "--fork".to_string(),
                fork_id.clone(),
                "--verdict-file".to_string(),
                verdict_path.clone(),
            ];
            if let Some(h) = &state.head_sha {
                bp.push("--expected-head".to_string());
                bp.push(h.clone());
            }
            let mut cmds = vec![bp];
            cmds.extend(coder_commands(
                cfg,
                state,
                *attempt,
                Some("verdict rework"),
                Some(verdict_path),
            ));
            cmds
        }
        PipelineAction::RunScopeAndFastGate { .. } => {
            // ScopeGate는 CLI 내부 git 검사다. 외부 fast gate가 설정돼 있으면 그 argv를
            // 그대로 노출하고, 미설정이면 외부 명령 0건(SkippedNotConfigured)을 표시한다.
            let rel_bundle = format!(".herdr/verify/evidence-bundle-{}.json", state.fork_id);
            let out_path = cfg.repo_dir.join(&rel_bundle);
            match load_fast_gate_config(&cfg.repo_dir) {
                Ok(Some(fast_cfg)) => vec![substitute_fast_gate_argv(
                    &fast_cfg.bundle_cmd,
                    &state.fork_id,
                    &out_path,
                )],
                _ if cfg.repo_dir.join("scripts/ci-evidence-bundle.mjs").exists() => vec![vec![
                    "node".to_string(),
                    "scripts/ci-evidence-bundle.mjs".to_string(),
                    "--out".to_string(),
                    rel_bundle,
                    "--json".to_string(),
                ]],
                _ if cfg.repo_dir.join("scripts/ci-fast-gate.mjs").exists() => vec![vec![
                    "node".to_string(),
                    "scripts/ci-fast-gate.mjs".to_string(),
                    "--json".to_string(),
                ]],
                _ => Vec::new(),
            }
        }
        PipelineAction::SpawnHypothesisRedesign {
            fork_id,
            failure_signature,
            failure_class,
            evidence_bundle_path,
            summary,
            ..
        } => {
            let sess = session_name("redesign", fork_id, Some(state.redesign_count.into()));
            let prompt = redesign_prompt(
                state,
                failure_signature,
                *failure_class,
                evidence_bundle_path.as_deref(),
                summary.as_deref(),
                "<runtime git/mistology context>",
            );
            let inner = advisor_inner_argv_with_prompt(cfg, prompt);
            let spawn = wrap_spawn_argv(
                cfg,
                &sess,
                "advisor",
                "file_read",
                None,
                Some(state.fork_id.as_str()),
                None,
                &inner,
            );
            vec![
                hc_run_argv(cfg, &sess, &cwd, &spawn),
                vec![
                    cfg.hc_bin.clone(),
                    "wait".to_string(),
                    sess.clone(),
                    "--json".to_string(),
                ],
                vec![
                    cfg.hc_bin.clone(),
                    "read".to_string(),
                    sess.clone(),
                    "--lines".to_string(),
                    ADVISOR_READ_LINES.to_string(),
                ],
                vec![cfg.hc_bin.clone(), "rm".to_string(), sess],
            ]
        }
        PipelineAction::SpawnVerifier { fork_id, .. } => {
            let sess = session_name("verifier", fork_id, Some(state.attempt));
            let vp = verdict::resolve_verdict_path(&cfg.repo_dir, fork_id);
            let inner = verifier_inner_argv(cfg, state, &vp);
            // coder(a0)가 종료되며 루트 fork를 닫으므로 verifier는 --fork 없이 자체 스텝 fork를 연다.
            // verdict JSON 내부 fork_id와 --parent-fork 모두 state.fork_id에 결속된다.
            let spawn = wrap_spawn_argv(
                cfg,
                &sess,
                "verifier",
                "file_read",
                None,
                Some(state.fork_id.as_str()),
                Some(&vp),
                &inner,
            );
            vec![
                hc_run_argv(cfg, &sess, &cwd, &spawn),
                vec![
                    cfg.hc_bin.clone(),
                    "wait".to_string(),
                    sess.clone(),
                    "--json".to_string(),
                ],
                vec![
                    cfg.hc_bin.clone(),
                    "get".to_string(),
                    sess.clone(),
                    "--json".to_string(),
                ],
                vec![cfg.hc_bin.clone(), "rm".to_string(), sess],
            ]
        }
        PipelineAction::SpawnAdvisorG3 { fork_id, .. } => {
            let sess = session_name("advisor-g3", fork_id, None);
            let inner = advisor_inner_argv(cfg, state);
            let spawn = wrap_spawn_argv(
                cfg,
                &sess,
                "advisor",
                "file_read",
                None,
                Some(state.fork_id.as_str()),
                None,
                &inner,
            );
            vec![
                hc_run_argv(cfg, &sess, &cwd, &spawn),
                vec![
                    cfg.hc_bin.clone(),
                    "wait".to_string(),
                    sess.clone(),
                    "--json".to_string(),
                ],
                vec![
                    cfg.hc_bin.clone(),
                    "read".to_string(),
                    sess.clone(),
                    "--lines".to_string(),
                    ADVISOR_READ_LINES.to_string(),
                ],
                vec![cfg.hc_bin.clone(), "rm".to_string(), sess],
                // [advisor:pass] 마커 확인 후에만 실행 — git push + gh pr create(ci-full 라벨 미부착)
                vec![
                    "git".to_string(),
                    "-C".to_string(),
                    cwd.display().to_string(),
                    "push".to_string(),
                    "-u".to_string(),
                    "origin".to_string(),
                    state.branch.clone(),
                ],
                vec![
                    "gh".to_string(),
                    "pr".to_string(),
                    "create".to_string(),
                    "--head".to_string(),
                    state.branch.clone(),
                    "--fill".to_string(),
                ],
            ]
        }
        PipelineAction::WakeSubleadEscalation { reason } => vec![vec![
            cfg.hc_bin.clone(),
            "send".to_string(),
            "<parent>".to_string(),
            format!("[pipeline] {} ESCALATED: {reason}", state.fork_id),
        ]],
        PipelineAction::EmitReadyPr { .. } | PipelineAction::None => Vec::new(),
    }
}

// ---------- hc 헬퍼 ----------

/// `hc get <t> --json` — 터미널 없음·실패는 None(스폰 필요 신호로 사용).
fn hc_get(hc: &str, term: &str) -> Option<Value> {
    let out = ProcCommand::new(hc)
        .args(["get", term, "--json"])
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

/// `hc wait <t> --timeout 300 --json` — 워커가 "일을 멈출 때"까지 블록한다(sleep·폴링 금지 계약).
const HC_WAIT_TIMEOUT_SECS: &str = "300";
/// `hc_run_to_exit` 대기 라운드 상한 — 6 × 300s = 1800s(30분) > `WRAP_MAX_MS`(1500s).
/// 기본 3×180s(9분)에서 조기 exit 1되어 `die_with_parent`로 정상 워커를 SIGHUP 종료하는 사고 방지.
const HC_WAIT_MAX_ROUNDS: usize = 6;

fn hc_wait(hc: &str, term: &str) -> Result<Value, String> {
    let out = ProcCommand::new(hc)
        .args(["wait", term, "--timeout", HC_WAIT_TIMEOUT_SECS, "--json"])
        .output()
        .map_err(|e| format!("hc 실행 불가: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "hc wait {term} 실패: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    serde_json::from_slice(&out.stdout).map_err(|e| format!("hc wait JSON 파싱 실패: {e}"))
}

/// `hc run --bg` 스폰 — 세션명은 호출자의 결정적 이름을 쓴다(재개 식별용).
fn hc_spawn(hc: &str, name: &str, cwd: &Path, argv: &[String]) -> Result<(), String> {
    let cwd_s = cwd.display().to_string();
    let mut args: Vec<&str> = vec!["run", "--bg", "--name", name, "--cwd", &cwd_s, "--"];
    args.extend(argv.iter().map(String::as_str));
    let out = ProcCommand::new(hc)
        .args(&args)
        .output()
        .map_err(|e| format!("hc 실행 불가: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "hc run --bg {name} 실패: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(())
}

/// `hc read <t> --lines <n>` — 종료 세션의 화면 꼬리(wrap 요약·advisor 마커 검출용).
fn hc_read(hc: &str, term: &str, lines: &str) -> String {
    ProcCommand::new(hc)
        .args(["read", term, "--lines", lines])
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// 종료된 워커 터미널 정리(`hc rm`) — 최선노력, 실패 무시.
fn hc_rm(hc: &str, term: &str) {
    let _ = ProcCommand::new(hc).args(["rm", term]).output();
}

/// 세션 상태 문자열(live/finished/…) — 없으면 None.
fn hc_session_state(info: Option<&Value>) -> Option<&str> {
    info.and_then(|v| v.get("state")).and_then(Value::as_str)
}

/// 워커 스폰-or-재개-or-대기 후 종료 정보를 반환한다.
/// finished면 결과 재사용, live면 대기만(크래시 재개), 없거나 dead/gone이면
/// 잔여 세션을 정리하고 새로 스폰한다 — 종결적 세션명 결정성의 핵심.
fn hc_run_to_exit(hc: &str, sess: &str, cwd: &Path, argv: &[String]) -> Result<Value, String> {
    let info = hc_get(hc, sess);
    match hc_session_state(info.as_ref()) {
        Some("finished") => return Ok(info.expect("checked")),
        Some("live") => {} // 재개 — 대기만 한다
        _ => {
            if info.is_some() {
                hc_rm(hc, sess); // dead/gone 잔여 세션 — 이름 충돌 방지로 선제 정리
            }
            hc_spawn(hc, sess, cwd, argv)?;
        }
    }
    // 비종료 사유(message·idle·300s 창 만료 등)로 wait가 조기 반환될 수 있어
    // `WRAP_MAX_MS`(1500s)를 충분히 덮는 상한(6×300s=1800s)까지 대기한다.
    for _ in 0..HC_WAIT_MAX_ROUNDS {
        let _ = hc_wait(hc, sess)?;
        let after = hc_get(hc, sess);
        if hc_session_state(after.as_ref()) == Some("finished") {
            return Ok(after.expect("checked"));
        }
    }
    Err(format!("hc 세션 {sess}이(가) 종료되지 않음"))
}

/// 종료 세션 정보 → 종료 코드(exit_code 우선, signal이면 128+sig, 둘 다 없으면 -1).
fn session_exit_code(info: &Value) -> i32 {
    info.get("exit_code")
        .and_then(Value::as_i64)
        .or_else(|| info.get("signal").and_then(Value::as_i64).map(|s| 128 + s))
        .unwrap_or(-1) as i32
}

/// 종료 코더 세션 → CoderExited. stalled는 `dg wrap` 요약 JSON을 터미널 화면에서 best-effort로 읽는다.
fn coder_event_from_session(hc: &str, sess: &str, info: &Value) -> PipelineEvent {
    let screen = hc_read(hc, sess, "60");
    let stalled = screen.contains("\"stalled\":true") || screen.contains("\"stalled\": true");
    PipelineEvent::CoderExited {
        exit_code: session_exit_code(info),
        head_sha: None, // 호출자가 git rev-parse로 채운다
        stalled,
    }
}

/// advisor 출력에서 판정 마커 추출 — 화면 전체를 훓어 **마지막** 유효 마커를 판정에 쓴다.
/// `[advisor:pass]`와 `[advisor:challenge:`가 **같은 줄에** 동시에 있으면 그 줄은 프롬프트
/// 에코(질문 문장 반향)로 간주해 무시한다 — 에코의 pass에 이끌려 잘못 통과하는 사고 방지.
fn advisor_marker(screen: &str) -> (bool, String) {
    let mut last: Option<(bool, String)> = None;
    for line in screen.lines() {
        if line.contains("[advisor:pass]") && line.contains("[advisor:challenge") {
            continue; // 프롬프트 에코 — 두 마커를 모두 나열한 지시문이다
        }
        if line.contains("[advisor:pass]") {
            last = Some((true, String::new()));
        } else if let Some(pos) = line.find("[advisor:challenge") {
            let tail = &line[pos + "[advisor:challenge".len()..];
            let reason = tail
                .trim_start_matches(':')
                .split(']')
                .next()
                .unwrap_or("")
                .trim();
            let reason = if reason.is_empty() {
                "(사유 없음)"
            } else {
                reason
            };
            last = Some((false, format!("advisor challenge: {reason}")));
        }
    }
    match last {
        Some((true, _)) => (true, String::new()),
        Some((false, reason)) => (false, reason),
        None => (
            false,
            "advisor 마커 없음([advisor:pass] 미검출)".to_string(),
        ),
    }
}

/// `gh pr create` 출력에서 PR 번호 추출 — `…/pull/<num>` 꼬리.
fn parse_pr_number(text: &str) -> Option<u64> {
    for token in text.split_whitespace() {
        if let Some(pos) = token.find("/pull/") {
            let digits: String = token[pos + 6..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty() {
                return digits.parse().ok();
            }
        }
    }
    None
}

// ---------- 실제 실행기 ----------

// ---------- ScopeGate 프리커밋 (HARNESS-D1) ----------

/// scope_gate git 검사 실패 통일 가드 메시지(fail-closed) — P1-3: git 수집 실패를
/// 절대 빈 값으로 흡수하지 않고 2행 가드로 반환한다.
fn scope_gate_git_fail(step: &str, detail: &str) -> String {
    format!(
        "[Guard] scope_gate git inspection failed: {step} — {detail}\nFix: 워크트리가 유효한 git 저장소인지·해당 git 하위 명령이 이 환경에서 정상 동작하는지 확인한 뒤 재시도하라"
    )
}

/// git 하위 명령 출력 — 실패·비성공은 None(판정 보류 아님, 호출자가 fail-closed 처리).
fn git_output(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = ProcCommand::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// scope_gate 전용 git 실행 — 스폰 오류·비성공(exit≠0)을 stderr·exit 코드 스니펫과
/// 함께 fail-closed Err로 바로 반환한다(P1-3: `unwrap_or_default()` 금지).
fn git_output_fail_closed(cwd: &Path, args: &[&str], step: &str) -> Result<String, String> {
    let out = ProcCommand::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .map_err(|e| scope_gate_git_fail(step, &format!("git 실행 불가: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stderr = stderr.trim();
        let detail = if stderr.is_empty() {
            format!("{}", out.status)
        } else {
            stderr.chars().take(200).collect()
        };
        return Err(scope_gate_git_fail(step, &detail));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// git ref 해석 검사 — `rev-parse --verify --quiet <ref>`: exit 0이면 Some(sha),
/// exit 1은 'ref 없음'(고립 저장소 — 다음 후보로), 그 외 실패는 Err(fail-closed).
fn git_verify_ref(cwd: &Path, r: &str) -> Result<Option<String>, String> {
    let out = ProcCommand::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["rev-parse", "--verify", "--quiet", r])
        .output()
        .map_err(|e| {
            scope_gate_git_fail("git rev-parse --verify", &format!("git 실행 불가: {e}"))
        })?;
    match out.status.code() {
        Some(0) => {
            let sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
            Ok(if sha.is_empty() { None } else { Some(sha) })
        }
        Some(1) => Ok(None), // --quiet 미해석 ref — 고립 저장소 후보
        _ => {
            let stderr = String::from_utf8_lossy(&out.stderr);
            let stderr = stderr.trim();
            let detail = if stderr.is_empty() {
                format!("{}", out.status)
            } else {
                stderr.chars().take(200).collect()
            };
            Err(scope_gate_git_fail("git rev-parse --verify", &detail))
        }
    }
}

/// `git status --porcelain -z` 파싱 — NUL 구분 엔트리(`XY <path>`). 리네임/카피(R·C)는
/// 다음 NUL 필드가 원본 경로다(실측: `R  new\0old\0`) — 원본(삭제 쪽)도 변경 경로로
/// 수집한다. 트래킹 삭제(`D`)·미트래킹(`??`)은 경로만 있으면 충분하다.
fn parse_porcelain_entries_z(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut fields = raw.split('\0');
    while let Some(entry) = fields.next() {
        // 최소 형식: 2자 상태 + 공백 + 경로
        if entry.len() < 4 {
            continue;
        }
        let xy = entry[..2].to_string();
        let path = entry[3..].to_string();
        if path.is_empty() {
            continue;
        }
        if xy.contains('R') || xy.contains('C') {
            if let Some(orig) = fields.next() {
                if !orig.is_empty() {
                    out.push(("D".to_string(), orig.to_string()));
                }
            }
        }
        out.push((xy, path));
    }
    out
}

/// diff 본문에서 추가된 라인 추출 — `+++ b/<path>` 헤더로 파일을 추적하고 `+` 라인
/// (`+++` 헤더 제외)만 모은다. 바이너리 패치 본문은 `+`로 시작하지 않으므로 안전하다.
fn parse_added_diff_lines(diff_text: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut cur_file = String::new();
    for line in diff_text.lines() {
        if line.starts_with("diff --git ") {
            cur_file.clear();
            continue;
        }
        if let Some(rest) = line.strip_prefix("+++ ") {
            let path = rest.split('\t').next().unwrap_or("").trim();
            cur_file = path.strip_prefix("b/").unwrap_or(path).to_string();
            continue;
        }
        if line.starts_with("--- ") {
            continue;
        }
        if !cur_file.is_empty() && line.starts_with('+') && !line.starts_with("+++") {
            let content = &line[1..];
            if !content.is_empty() {
                out.push((cur_file.clone(), content.to_string()));
            }
        }
    }
    out
}

/// ScopeGate 프리커밋 — 코더 종료 후 변경분을 수집·검증해 통과 시에만 **명시적 경로**
/// 스테이징(`git add -- <paths>`, 절대 `-A` 아님)과 로컬 커밋을 수행한다.
/// 차단 시 git add/commit 0회 + `Err(guard_message)` — 호출자(run_coder)는 이를
/// exit_code 1 fail-closed로 바꿔 재작업/에스컬레이션 경로로 보낸다.
/// P1-3: git 수집(rev-parse HEAD·ref 해석·merge-base·status --porcelain -z·
/// diff --name-only·diff --binary)은 어느 하위 명령이 실패해도 fail-closed
/// `Err("[Guard] scope_gate git inspection failed: …\nFix: …")`다 — 빈 값 흡수 없음.
/// 반환: `Ok(Some(new_head))` 커밋 생성·`Ok(None)` 커밋할 것 없음·`Err` 차단.
fn enforce_scope_gate_and_commit(
    cwd: &Path,
    repo_dir: &Path,
    state: &PipelineState,
    pre_head: Option<&str>,
) -> Result<Option<String>, String> {
    let cwd_s = cwd.display().to_string();
    // HEAD 확보 — 못 얻으면 fail-closed(스코프 게이트는 커밋 없이 통과시키지 않는다).
    // P1-3: git 실패는 stderr·exit 코드를 실은 '[Guard] scope_gate git inspection
    // failed' 가드로 반환한다(빈 값 흡수 금지).
    let head_raw = git_output_fail_closed(cwd, &["rev-parse", "HEAD"], "git rev-parse HEAD")?;
    let head = head_raw.trim().to_string();
    if head.is_empty() {
        return Err(scope_gate_git_fail(
            "git rev-parse HEAD",
            "HEAD가 비어 있음 — 워크트리가 유효한 git 저장소인지 확인하라",
        ));
    }

    // base 결정 — pre_head ≠ HEAD면 pre_head, 아니면 origin/main → main 순서로 merge-base.
    // P1-3: ref 자체가 없는 고립 임시 저장소(pre_head==HEAD)만 base=None(porcelain-only
    // 판정, committed_paths=vec![])이고, git 하위 명령 실패(스폰 오류·exit≠0)는 예외 없이
    // fail-closed Err다 — ref 해석은 `rev-parse --verify --quiet`(exit 1=미해석)로만
    // '없음'을 판별하고, 해석된 ref의 merge-base·diff 실패는 진짜 실패로 처리한다.
    let base: Option<String> = match pre_head.filter(|p| *p != head) {
        Some(p) => Some(p.to_string()),
        None => {
            let mut resolved: Option<String> = None;
            for r in ["origin/main", "main"] {
                if git_verify_ref(cwd, r)?.is_none() {
                    continue;
                }
                let step = format!("git merge-base HEAD {r}");
                let mb = git_output_fail_closed(cwd, &["merge-base", "HEAD", r], &step)?;
                let mb = mb.trim();
                if !mb.is_empty() {
                    resolved = Some(mb.to_string());
                    break;
                }
            }
            resolved
        }
    };
    let committed_paths: Vec<String> = match &base {
        Some(b) => {
            let step = format!("git diff --name-only {b}..HEAD");
            let names = git_output_fail_closed(
                cwd,
                &["diff", "--name-only", &format!("{b}..HEAD")],
                &step,
            )?;
            names
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string)
                .collect()
        }
        None => Vec::new(),
    };

    // porcelain — NUL 구분(리네임 원본 포함). `--untracked-files=all`로 신규 디렉터리가
    // `?? src/`처럼 디렉터리로 접히지 않게 파일 단위로 나열하게 한다(명시적 경로
    // 스테이징·미트래킹 본문 스캔이 파일 경로를 필요로 한다). 실패는 fail-closed(P1-3).
    let status_z = git_output_fail_closed(
        cwd,
        &["status", "--porcelain", "-z", "--untracked-files=all"],
        "git status --porcelain -z",
    )?;
    let entries = parse_porcelain_entries_z(&status_z);
    let porcelain_paths: Vec<String> = entries.iter().map(|(_, p)| p.clone()).collect();

    // 추가 라인 — base 있으면 base→작업트리 diff, 없으면 HEAD↔작업트리 diff.
    // 미트래킹 파일은 diff에 없으므로 본문을 직접 읽어 누출 스캔에 포함한다.
    // P1-3: 두 경로 모두 git 실패 시 fail-closed Err(빈 diff 흡수 금지).
    let diff_raw = match &base {
        Some(b) => {
            let step = format!("git diff --binary {b}");
            git_output_fail_closed(cwd, &["diff", "--binary", b], &step)?
        }
        None => {
            git_output_fail_closed(cwd, &["diff", "--binary", "HEAD"], "git diff --binary HEAD")?
        }
    };
    let mut added_diff_lines = parse_added_diff_lines(&diff_raw);
    for (xy, p) in &entries {
        if xy == "??" {
            if let Ok(content) = std::fs::read_to_string(cwd.join(p)) {
                for line in content.lines() {
                    if !line.trim().is_empty() {
                        added_diff_lines.push((p.clone(), line.to_string()));
                    }
                }
            }
        }
    }

    // 순수 판정 — limits는 저장소 루트(.herdr/limits.json) 기준 maxChangedFiles
    let max_changed_files = dgate_core::limits::load_for_cwd(repo_dir, None)
        .limits
        .max_changed_files;
    let input = dgate_core::pipeline::ScopeGateInput {
        scope_glob: state.scope_glob.clone(),
        max_changed_files,
        committed_paths,
        porcelain_paths,
        added_diff_lines,
    };
    let verdict = dgate_core::pipeline::evaluate_scope_gate(&input);
    if !verdict.allowed {
        return Err(verdict.guard_message.unwrap_or_else(|| {
            "[Guard] scope_gate blocked\nFix: 스코프·상한·금지 파일·누출 위반 해소 후 재커밋하라".to_string()
        }));
    }
    if verdict.stageable_paths.is_empty() {
        return Ok(None); // 클린 워크트리 — 커밋 no-op
    }

    // 명시적 경로 스테이징 — 절대 `git add -A`가 아니다(.herdr 산출물·외부 파일 방지)
    let mut add_args: Vec<&str> = vec!["-C", &cwd_s, "add", "--"];
    add_args.extend(verdict.stageable_paths.iter().map(String::as_str));
    let add = ProcCommand::new("git")
        .args(&add_args)
        .output()
        .map_err(|e| format!("git add 실행 불가: {e}"))?;
    if !add.status.success() {
        return Err(format!(
            "[Guard] scope_gate blocked: git add 실패 — {}\nFix: 스테이징 실패 원인 해소 후 재시도하라",
            String::from_utf8_lossy(&add.stderr).trim()
        ));
    }
    let msg = format!(
        "chore(pipeline): scope-gated commit {} attempt {}",
        state.fork_id, state.attempt
    );
    let commit = ProcCommand::new("git")
        .args(["-C", &cwd_s, "commit", "-m", &msg])
        .output()
        .map_err(|e| format!("git commit 실행 불가: {e}"))?;
    if !commit.status.success() {
        return Err(format!(
            "[Guard] scope_gate blocked: git commit 실패 — {}\nFix: 커밋 실패 원인 해소 후 재시도하라",
            String::from_utf8_lossy(&commit.stderr).trim()
        ));
    }
    Ok(git_output(cwd, &["rev-parse", "HEAD"]).map(|s| s.trim().to_string()))
}

// ---------- Scope/FastGate·EvidenceBundle 실행 (HARNESS-D2a) ----------

/// 타임아웃을 적용한 로컬 명령 실행 — stdout/stderr를 모두 수집하고 시간 초과 시
/// 자식을 kill한다. plan_cmd/bundle_cmd는 사용자 저장소가 명시적으로 등록한 명령이다.
fn run_local_command(
    argv: &[String],
    cwd: &Path,
    timeout_secs: Option<u64>,
) -> Result<(bool, String, String), String> {
    let Some(program) = argv.first() else {
        return Err("fast gate command가 비어 있습니다".to_string());
    };
    let mut child = ProcCommand::new(program)
        .args(&argv[1..])
        .current_dir(cwd)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| format!("fast gate command 실행 불가 {program}: {e}"))?;
    let deadline = timeout_secs
        .map(|secs| std::time::Instant::now() + std::time::Duration::from_secs(secs.max(1)));
    loop {
        if let Some(_status) = child
            .try_wait()
            .map_err(|e| format!("fast gate command 대기 실패: {e}"))?
        {
            let output = child
                .wait_with_output()
                .map_err(|e| format!("fast gate command 출력 수집 실패: {e}"))?;
            return Ok((
                output.status.success(),
                String::from_utf8_lossy(&output.stdout).into_owned(),
                String::from_utf8_lossy(&output.stderr).into_owned(),
            ));
        }
        if deadline.is_some_and(|d| std::time::Instant::now() >= d) {
            let _ = child.kill();
            let output = child.wait_with_output().ok();
            let stderr = output
                .as_ref()
                .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
                .unwrap_or_default();
            return Err(format!(
                "fast gate command timeout({}초): {stderr}",
                timeout_secs.unwrap_or(0)
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

fn load_fast_gate_config(repo_dir: &Path) -> Result<Option<FastGateConfig>, String> {
    let path = repo_dir.join(".herdr/fast-gate.json");
    if !path.exists() {
        return Ok(None);
    }
    let raw = std::fs::read_to_string(&path)
        .map_err(|e| format!("[Guard] fast_gate_config 읽기 실패 {}: {e}", path.display()))?;
    let cfg: FastGateConfig = serde_json::from_str(&raw).map_err(|e| {
        format!(
            "[Guard] fast_gate_config JSON 파싱 실패 {}: {e}",
            path.display()
        )
    })?;
    if cfg.schema_version != 1 || cfg.bundle_cmd.is_empty() {
        return Err(
            "[Guard] fast_gate_config schema_version!=1 또는 bundle_cmd 비어 있음".to_string(),
        );
    }
    Ok(Some(cfg))
}

fn substitute_fast_gate_argv(argv: &[String], fork_id: &str, out_path: &Path) -> Vec<String> {
    let out = out_path.display().to_string();
    let mut has_out = false;
    let mapped: Vec<String> = argv
        .iter()
        .map(|token| {
            if token.contains("{out}") {
                has_out = true;
            }
            token.replace("{out}", &out).replace("{fork_id}", fork_id)
        })
        .collect();
    if has_out {
        mapped
    } else {
        let mut with_out = mapped;
        with_out.push("--out".to_string());
        with_out.push(out);
        with_out
    }
}

fn command_summary(stdout: &str, stderr: &str) -> String {
    let text = if stderr.trim().is_empty() {
        stdout
    } else {
        stderr
    };
    text.trim().chars().take(500).collect()
}

/// 저장소 fast gate/evidence bundle을 감지해 실행한다. 아무 설정도 없으면 통과로
/// 위장하지 않고 `SkippedNotConfigured`를 정직하게 반환한다.
fn execute_fast_gate(
    cfg: &ExecConfig,
    state: &PipelineState,
    head_sha: Option<&str>,
) -> (
    FastGateStatus,
    Option<EvidenceBundleRef>,
    Option<String>,
    Option<VerificationFailureClass>,
    Option<String>,
) {
    let repo = &cfg.repo_dir;
    let rel_bundle = format!(".herdr/verify/evidence-bundle-{}.json", state.fork_id);
    let out_path = repo.join(&rel_bundle);
    if let Some(parent) = out_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let configured = match load_fast_gate_config(repo) {
        Ok(cfg) => cfg,
        Err(err) => {
            let sig = canonical_signature_for(
                VerificationFailureClass::TestFail,
                "fast_gate_config",
                &err,
            );
            return (
                FastGateStatus::Failed,
                None,
                Some(err),
                Some(VerificationFailureClass::TestFail),
                Some(sig),
            );
        }
    };

    let mut bundle_cmd: Option<Vec<String>> = None;
    let mut fast_only_cmd: Option<Vec<String>> = None;
    let timeout_secs;
    if let Some(fast_cfg) = configured {
        timeout_secs = fast_cfg.timeout_secs;
        if let Some(plan_cmd) = fast_cfg.plan_cmd.as_ref().filter(|cmd| !cmd.is_empty()) {
            let argv = substitute_fast_gate_argv(plan_cmd, &state.fork_id, &out_path);
            match run_local_command(&argv, repo, timeout_secs) {
                Ok((true, _, _)) => {}
                Ok((false, stdout, stderr)) => {
                    let summary = command_summary(&stdout, &stderr);
                    let sig = canonical_signature_for(
                        VerificationFailureClass::TestFail,
                        "fast_gate_plan",
                        &summary,
                    );
                    return (
                        FastGateStatus::Failed,
                        None,
                        Some(summary),
                        Some(VerificationFailureClass::TestFail),
                        Some(sig),
                    );
                }
                Err(err) => {
                    let sig = canonical_signature_for(
                        VerificationFailureClass::EnvFlake,
                        "fast_gate_plan",
                        &err,
                    );
                    return (
                        FastGateStatus::Failed,
                        None,
                        Some(err),
                        Some(VerificationFailureClass::EnvFlake),
                        Some(sig),
                    );
                }
            }
        }
        bundle_cmd = Some(substitute_fast_gate_argv(
            &fast_cfg.bundle_cmd,
            &state.fork_id,
            &out_path,
        ));
    } else {
        timeout_secs = None;
        let evidence_script = repo.join("scripts/ci-evidence-bundle.mjs");
        let fast_script = repo.join("scripts/ci-fast-gate.mjs");
        if evidence_script.exists() {
            bundle_cmd = Some(vec![
                "node".to_string(),
                "scripts/ci-evidence-bundle.mjs".to_string(),
                "--out".to_string(),
                rel_bundle.clone(),
                "--json".to_string(),
            ]);
        } else if fast_script.exists() {
            fast_only_cmd = Some(vec![
                "node".to_string(),
                "scripts/ci-fast-gate.mjs".to_string(),
                "--json".to_string(),
            ]);
        }
    }

    if let Some(argv) = bundle_cmd {
        let run = run_local_command(&argv, repo, timeout_secs);
        return match run {
            Ok((true, _, _)) => match evidence_bundle_ref_from_file(repo, &rel_bundle) {
                Ok(bundle) => {
                    if let Some(expected_head) = head_sha.filter(|h| !h.trim().is_empty()) {
                        if !crate::commands::pipeline::verdict_head_matches_public(
                            expected_head,
                            &bundle.head_sha,
                        ) {
                            let summary = format!(
                                "evidence bundle head_sha {}가 현재 HEAD {expected_head}와 불일치",
                                bundle.head_sha
                            );
                            let sig = canonical_signature_for(
                                VerificationFailureClass::StaleVerdict,
                                "evidence_bundle_head",
                                &summary,
                            );
                            return (
                                FastGateStatus::Failed,
                                Some(bundle),
                                Some(summary),
                                Some(VerificationFailureClass::StaleVerdict),
                                Some(sig),
                            );
                        }
                    }
                    (FastGateStatus::Passed, Some(bundle), None, None, None)
                }
                Err(err) => {
                    let sig = canonical_signature_for(
                        VerificationFailureClass::TestFail,
                        "evidence_bundle",
                        &err,
                    );
                    (
                        FastGateStatus::Failed,
                        None,
                        Some(err),
                        Some(VerificationFailureClass::TestFail),
                        Some(sig),
                    )
                }
            },
            Ok((false, stdout, stderr)) => {
                let summary = command_summary(&stdout, &stderr);
                let sig = canonical_signature_for(
                    VerificationFailureClass::TestFail,
                    "evidence_bundle_cmd",
                    &summary,
                );
                (
                    FastGateStatus::Failed,
                    None,
                    Some(summary),
                    Some(VerificationFailureClass::TestFail),
                    Some(sig),
                )
            }
            Err(err) => {
                let sig = canonical_signature_for(
                    VerificationFailureClass::EnvFlake,
                    "evidence_bundle_cmd",
                    &err,
                );
                (
                    FastGateStatus::Failed,
                    None,
                    Some(err),
                    Some(VerificationFailureClass::EnvFlake),
                    Some(sig),
                )
            }
        };
    }

    if let Some(argv) = fast_only_cmd {
        let run = run_local_command(&argv, repo, timeout_secs);
        return match run {
            Ok((true, stdout, _)) => (
                FastGateStatus::Passed,
                None,
                Some(command_summary(&stdout, "")),
                None,
                None,
            ),
            Ok((false, stdout, stderr)) => {
                let summary = command_summary(&stdout, &stderr);
                let sig = canonical_signature_for(
                    VerificationFailureClass::TestFail,
                    "fast_gate",
                    &summary,
                );
                (
                    FastGateStatus::Failed,
                    None,
                    Some(summary),
                    Some(VerificationFailureClass::TestFail),
                    Some(sig),
                )
            }
            Err(err) => {
                let sig =
                    canonical_signature_for(VerificationFailureClass::EnvFlake, "fast_gate", &err);
                (
                    FastGateStatus::Failed,
                    None,
                    Some(err),
                    Some(VerificationFailureClass::EnvFlake),
                    Some(sig),
                )
            }
        };
    }

    (FastGateStatus::SkippedNotConfigured, None, None, None, None)
}

/// EvidenceBundle 생성 스크립트 계약에는 7자 이상 prefix 일치 규칙을 적용한다.
/// verdict.rs 내부 head_matches와 같은 약칭 허용 의미를 외부 스크립트 비교에 사용한다.
pub fn verdict_head_matches_public(expected: &str, actual: &str) -> bool {
    if expected == actual {
        return true;
    }
    let (shorter, longer) = if expected.len() <= actual.len() {
        (expected, actual)
    } else {
        (actual, expected)
    };
    shorter.len() >= 7 && longer.starts_with(shorter)
}

// ---------- HypothesisRedesign(AdvisorG2) ----------

fn redesign_prompt(
    state: &PipelineState,
    failure_signature: &str,
    failure_class: VerificationFailureClass,
    evidence_bundle_path: Option<&str>,
    summary: Option<&str>,
    context: &str,
) -> String {
    format!(
        "AdvisorG2 가설 재설계 — fork {fk}의 동일 원인 검증 실패가 2회 연속 발생했다. \
         기존 접근을 반복하지 말고 root-cause 가설을 바꿔라. failure_class={class}, \
         failure_signature={sig}, evidence_bundle={bundle}, failure_summary={summary}. \
         읽기 전용 컨텍스트:\n{context}\n\n반드시 하나의 JSON 객체만 출력하라: \
         {{\"schema_version\":1,\"root_cause_hypothesis\":\"...\",\"rejected_approach\":\"...\",\
         \"new_approach\":\"...\",\"proposed_files\":[\"...\"],\"requires_scope_expansion\":false}}. \
         proposed_files는 최대 5개, 현재 scope {scope:?} 안이어야 한다.",
        fk = state.fork_id,
        class = failure_class.as_str(),
        sig = failure_signature,
        bundle = evidence_bundle_path.unwrap_or("(none)"),
        summary = summary.unwrap_or("(none)"),
        context = context,
        scope = state.scope_glob,
    )
}

fn extract_json_object(text: &str) -> Option<Value> {
    let bytes = text.as_bytes();
    let mut start = None;
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escape = false;
    for (i, b) in bytes.iter().enumerate() {
        let ch = *b as char;
        if in_string {
            if escape {
                escape = false;
            } else if ch == '\\' {
                escape = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '{' => {
                if depth == 0 {
                    start = Some(i);
                }
                depth += 1;
            }
            '}' if depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    if let Some(st) = start {
                        if let Ok(v) = serde_json::from_str::<Value>(&text[st..=i]) {
                            return Some(v);
                        }
                    }
                    start = None;
                }
            }
            _ => {}
        }
    }
    None
}

fn read_redesign_max_changed_files(repo_dir: &Path) -> usize {
    dgate_core::limits::load_for_cwd(repo_dir, None)
        .limits
        .max_changed_files
        .clamp(1, pipeline::DEFAULT_MAX_CHANGED_FILES)
}

/// 실제 실행기 — hc+`dg wrap` 워커 스폰·대기·결과 수집. 모든 외부 명령은
/// `plan_commands`와 동일한 argv로 실행된다(dry-run 출력 = 실제 실행 명령).
pub struct RealPipelineExecutor {
    pub cfg: ExecConfig,
    coder_base_heads: BTreeMap<String, Option<String>>,
}

impl RealPipelineExecutor {
    pub fn new(cfg: ExecConfig) -> Self {
        Self {
            cfg,
            coder_base_heads: BTreeMap::new(),
        }
    }

    fn resolve_pre_coder_head(&self, state: &PipelineState) -> Option<String> {
        verdict::resolve_git_head(&worker_cwd(&self.cfg, state))
    }

    /// 경량 읽기전용 explore 세션 실행 → 출력 캡처 → `.herdr/context/<fork_id>-map.md` 저장 → ExploreExited.
    /// 탐색이 실패하거나 스톨해도 fail-open으로 ExploreExited를 반환해 코더 진행을 막지 않는다.
    fn run_explore(
        &self,
        state: &PipelineState,
        context_map_path: &str,
    ) -> Result<Option<PipelineEvent>, String> {
        let sess = session_name("explore", &state.fork_id, None);
        let cwd = worker_cwd(&self.cfg, state);
        let inner = explore_inner_argv(&self.cfg, state);
        let mut argv = wrap_spawn_argv(
            &self.cfg,
            &sess,
            "explore",
            "file_read",
            None,
            Some(state.fork_id.as_str()),
            None,
            &inner,
        );
        for i in 0..argv.len().saturating_sub(1) {
            if argv[i] == "--stall-ms" {
                argv[i + 1] = EXPLORE_STALL_MS.to_string();
            } else if argv[i] == "--max-ms" {
                argv[i + 1] = EXPLORE_MAX_MS.to_string();
            }
        }
        let info = match hc_run_to_exit(&self.cfg.hc_bin, &sess, &cwd, &argv) {
            Ok(i) => i,
            Err(e) => {
                eprint_line(&format!(
                    "[pipeline run] explore 스폰/대기 실패(fail-open): {e}"
                ));
                hc_rm(&self.cfg.hc_bin, &sess);
                return Ok(Some(PipelineEvent::ExploreExited {
                    exit_code: 1,
                    context_map_path: None,
                    stalled: false,
                }));
            }
        };
        let exit_code = session_exit_code(&info);
        let screen = hc_read(&self.cfg.hc_bin, &sess, EXPLORE_READ_LINES);
        let stalled = screen.contains("\"stalled\":true") || screen.contains("\"stalled\": true");
        hc_rm(&self.cfg.hc_bin, &sess);

        let saved_path = if exit_code == 0 && !stalled && !screen.trim().is_empty() {
            let full_path = if Path::new(context_map_path).is_absolute() {
                PathBuf::from(context_map_path)
            } else {
                cwd.join(context_map_path)
            };
            if let Some(parent) = full_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let header = format!(
                "# Context Pack — {} (auto-generated by lightweight explore scout)\n\n",
                state.fork_id
            );
            let content = format!("{header}{}\n", screen.trim());
            match std::fs::write(&full_path, content) {
                Ok(()) => Some(context_map_path.to_string()),
                Err(e) => {
                    eprint_line(&format!(
                        "[pipeline run] context map 저장 실패(fail-open): {e}"
                    ));
                    None
                }
            }
        } else {
            None
        };

        Ok(Some(PipelineEvent::ExploreExited {
            exit_code,
            context_map_path: saved_path,
            stalled,
        }))
    }

    /// coder 세션 실행 → CoderExited. 세션명은 attempt와 결속해 재스폰을 구분한다.
    /// 코더 기동 전 HEAD(pre_head)를 기록해 종료 후 스코프 게이트의 커밋 비교 기준으로 쓴다.
    /// 게이트 차단 시 커밋 0회 + exit 1로 재작업/에스컬레이션 경로로 fail-closed한다.
    fn run_coder(
        &mut self,
        state: &PipelineState,
        attempt: u32,
        feedback: Option<&str>,
        verdict_path: Option<&str>,
    ) -> Result<Option<PipelineEvent>, String> {
        let sess = session_name("coder", &state.fork_id, Some(attempt));
        let cwd = worker_cwd(&self.cfg, state);
        let inner = coder_inner_argv(state, attempt, feedback, verdict_path);
        let step_fork = (attempt == 0).then_some(state.fork_id.as_str());
        let parent_fork = (attempt > 0).then_some(state.fork_id.as_str());
        let argv = wrap_spawn_argv(
            &self.cfg,
            &sess,
            "coder",
            "file_edit",
            step_fork,
            parent_fork,
            None,
            &inner,
        );
        // HARNESS-D2a — 코더 프로세스 실행과 ScopeGate/FastGate 판정을 분리한다.
        // 여기서는 기동 전 HEAD만 기록하고, 게이트는 RunScopeAndFastGate 액션에서 실행한다.
        let pre_head = verdict::resolve_git_head(&cwd);
        self.coder_base_heads
            .insert(format!("{}:{}", state.fork_id, attempt), pre_head);
        let info = hc_run_to_exit(&self.cfg.hc_bin, &sess, &cwd, &argv)?;
        let mut event = coder_event_from_session(&self.cfg.hc_bin, &sess, &info);
        if let PipelineEvent::CoderExited { head_sha, .. } = &mut event {
            if head_sha.is_none() {
                *head_sha = verdict::resolve_git_head(&cwd);
            }
        }
        hc_rm(&self.cfg.hc_bin, &sess);
        Ok(Some(event))
    }

    /// ScopeGate + 저장소 fast gate/evidence bundle 실행 — verifier 스폰 전 로컬 hard gate.
    /// ScopeGate 차단은 ScopeViolation으로 분류하고, fast gate 미설정은 절대 통과로
    /// 위장하지 않고 SkippedNotConfigured를 이벤트에 담는다.
    fn run_scope_and_fast_gate(
        &mut self,
        state: &PipelineState,
        attempt: u32,
    ) -> Result<Option<PipelineEvent>, String> {
        let cwd = worker_cwd(&self.cfg, state);
        let key = format!("{}:{}", state.fork_id, attempt);
        let pre_head = self
            .coder_base_heads
            .get(&key)
            .cloned()
            .flatten()
            .or_else(|| state.coder_base_head.clone());
        let mut head_sha = state.head_sha.clone();
        match enforce_scope_gate_and_commit(&cwd, &self.cfg.repo_dir, state, pre_head.as_deref()) {
            Ok(Some(new_head)) => head_sha = Some(new_head),
            Ok(None) => {
                if head_sha.is_none() {
                    head_sha = verdict::resolve_git_head(&cwd);
                }
            }
            Err(guard_message) => {
                let signature = canonical_signature_for(
                    VerificationFailureClass::ScopeViolation,
                    "scope_gate",
                    &guard_message,
                );
                return Ok(Some(PipelineEvent::ScopeAndFastGateCompleted {
                    passed: false,
                    head_sha: verdict::resolve_git_head(&cwd).or(head_sha),
                    fast_gate_status: FastGateStatus::Failed,
                    evidence_bundle: None,
                    failure_class: Some(VerificationFailureClass::ScopeViolation),
                    failure_signature: Some(signature),
                    summary: Some(guard_message),
                }));
            }
        }

        let (status, evidence_bundle, summary, failure_class, failure_signature) =
            execute_fast_gate(&self.cfg, state, head_sha.as_deref());
        let passed = !matches!(status, FastGateStatus::Failed);
        Ok(Some(PipelineEvent::ScopeAndFastGateCompleted {
            passed,
            head_sha,
            fast_gate_status: status,
            evidence_bundle,
            failure_class,
            failure_signature,
            summary,
        }))
    }

    /// AdvisorG2 가설 재설계 실행 — 출력 JSON을 artifact로 정규화 저장하고 상태머신이
    /// ScopeCheck 재진입을 하도록 HypothesisRedesignCompleted를 반환한다.
    fn run_hypothesis_redesign(
        &self,
        state: &PipelineState,
        failure_signature: &str,
        failure_class: VerificationFailureClass,
        evidence_bundle_path: Option<&str>,
        summary: Option<&str>,
    ) -> Result<Option<PipelineEvent>, String> {
        let sess = session_name(
            "redesign",
            &state.fork_id,
            Some(state.redesign_count.into()),
        );
        let cwd = worker_cwd(&self.cfg, state);
        let diff_stat = git_output(&cwd, &["diff", "--stat"]).unwrap_or_default();
        let query = summary.unwrap_or(failure_class.as_str());
        let mistology = ProcCommand::new("mistology")
            .args(["search", query])
            .current_dir(&self.cfg.repo_dir)
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).into_owned())
            .unwrap_or_default();
        let context = format!(
            "git diff --stat:
{}

mistology search(best-effort):
{}",
            diff_stat.trim(),
            mistology.trim()
        );
        let prompt = redesign_prompt(
            state,
            failure_signature,
            failure_class,
            evidence_bundle_path,
            summary,
            &context,
        );
        let inner = advisor_inner_argv_with_prompt(&self.cfg, prompt);
        if argv_uses_codex(&inner) {
            codex_route_guard(std::env::var_os("CODEX_HOME").as_deref().map(Path::new))?;
        }
        let argv = wrap_spawn_argv(
            &self.cfg,
            &sess,
            "advisor",
            "file_read",
            None,
            Some(state.fork_id.as_str()),
            None,
            &inner,
        );
        let _info = hc_run_to_exit(&self.cfg.hc_bin, &sess, &cwd, &argv)?;
        let screen = hc_read(&self.cfg.hc_bin, &sess, ADVISOR_READ_LINES);
        hc_rm(&self.cfg.hc_bin, &sess);
        let max_changed_files = Some(read_redesign_max_changed_files(&self.cfg.repo_dir));
        let artifact_path = format!(
            ".herdr/verify/redesign-{}-r{}.json",
            state.fork_id,
            state.redesign_count.saturating_add(1)
        );
        let parsed = extract_json_object(&screen)
            .and_then(|value| serde_json::from_value::<HypothesisRedesignArtifact>(value).ok());
        match parsed {
            Some(artifact) => {
                let full_path = self.cfg.repo_dir.join(&artifact_path);
                if let Some(parent) = full_path.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let raw = serde_json::to_string_pretty(&artifact)
                    .map_err(|e| format!("redesign artifact 직렬화 실패: {e}"))?;
                std::fs::write(&full_path, raw).map_err(|e| {
                    format!("redesign artifact 저장 실패 {}: {e}", full_path.display())
                })?;
                Ok(Some(PipelineEvent::HypothesisRedesignCompleted {
                    passed: true,
                    artifact_path: Some(artifact_path),
                    artifact: Some(artifact),
                    max_changed_files,
                    reason: None,
                }))
            }
            None => Ok(Some(PipelineEvent::HypothesisRedesignCompleted {
                passed: false,
                artifact_path: None,
                artifact: None,
                max_changed_files,
                reason: Some(
                    "AdvisorG2 출력에서 HypothesisRedesignArtifact JSON을 파싱하지 못했습니다"
                        .to_string(),
                ),
            })),
        }
    }

    /// verifier 세션 실행 → VerdictReceived. verdict 판정은 `validate_verdict_file`의
    /// fail-closed `effective_decision`을 그대로 쓴다(무효·stale → Human → 에스컬레이션).
    /// HARNESS-D1: codex 검증자는 스폰 전 라우팅 가드(CODEX_HOME→HOME/USERPROFILE 폴백)
    /// 를 통과해야 한다 — 커스텀 provider 재라우팅은 fail-closed.
    fn run_verifier(&self, state: &PipelineState) -> Result<Option<PipelineEvent>, String> {
        let sess = session_name("verifier", &state.fork_id, Some(state.attempt));
        let cwd = worker_cwd(&self.cfg, state);
        let vp = verdict::resolve_verdict_path(&self.cfg.repo_dir, &state.fork_id);
        if let Some(dir) = vp.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let inner = verifier_inner_argv(&self.cfg, state, &vp);
        if argv_uses_codex(&inner) {
            codex_route_guard(std::env::var_os("CODEX_HOME").as_deref().map(Path::new))?;
        }
        let argv = wrap_spawn_argv(
            &self.cfg,
            &sess,
            "verifier",
            "file_read",
            None,
            Some(state.fork_id.as_str()),
            Some(&vp),
            &inner,
        );
        let _info = hc_run_to_exit(&self.cfg.hc_bin, &sess, &cwd, &argv)?;
        hc_rm(&self.cfg.hc_bin, &sess);
        let v = verdict::validate_verdict_file(
            &vp,
            &ValidateVerdictOptions {
                expected_fork_id: state.fork_id.clone(),
                expected_head: state.head_sha.clone(),
            },
        );
        // PASS 판정도 decision.db에 자동 역귀속(closed_by='verifier', neon_verdict='pass')해
        // 교차검증 실적이 누락되지 않게 보장한다(rework는 BackpropAndRespawnCoder에서 처리).
        if matches!(
            v.effective_decision,
            dgate_core::verdict::VerdictDecision::Pass
        ) {
            let mut bp_args = vec![
                "backprop".to_string(),
                "--fork".to_string(),
                state.fork_id.clone(),
                "--verdict-file".to_string(),
                vp.display().to_string(),
            ];
            if let Some(h) = &state.head_sha {
                bp_args.push("--expected-head".to_string());
                bp_args.push(h.clone());
            }
            let _ = ProcCommand::new(&self.cfg.dg_bin)
                .args(&bp_args)
                .current_dir(&self.cfg.repo_dir)
                .output();
        }
        let (decision, coupled_errors) = enforce_verdict_bundle_coupling(&v, state);
        for err in coupled_errors.iter().filter(|e| !v.errors.contains(e)) {
            eprint_line(&format!(
                "[pipeline run] verdict evidence bundle coupling: {err}"
            ));
        }
        let (failure_class, failure_signature, failure_target) = verdict_failure_parts(&v);
        Ok(Some(PipelineEvent::VerdictReceived {
            decision,
            verdict_path: vp.display().to_string(),
            failure_class,
            failure_signature,
            failure_target,
        }))
    }

    /// advisor-g3 세션 실행 → `[advisor:pass]` 마커 확인 → push + `gh pr create`
    /// → Merge Seal 발급 → AdvisorG3Result. pass인데 pr_number를 못 얻으면 상태머신이
    /// 프로토콜 위반으로 에스컬레이션한다(fail-closed — 여기서 추정하지 않는다).
    /// 봉인 발급 실패도 fail-closed(pass로 보고하지 않는다).
    /// HARNESS-D1: codex 자문자는 스폰 전 라우팅 가드를 통과해야 한다.
    fn run_advisor_g3(&self, state: &PipelineState) -> Result<Option<PipelineEvent>, String> {
        let sess = session_name("advisor-g3", &state.fork_id, None);
        let cwd = worker_cwd(&self.cfg, state);
        let inner = advisor_inner_argv(&self.cfg, state);
        if argv_uses_codex(&inner) {
            codex_route_guard(std::env::var_os("CODEX_HOME").as_deref().map(Path::new))?;
        }
        let argv = wrap_spawn_argv(
            &self.cfg,
            &sess,
            "advisor",
            "file_read",
            None,
            Some(state.fork_id.as_str()),
            None,
            &inner,
        );
        let _info = hc_run_to_exit(&self.cfg.hc_bin, &sess, &cwd, &argv)?;
        let screen = hc_read(&self.cfg.hc_bin, &sess, ADVISOR_READ_LINES);
        hc_rm(&self.cfg.hc_bin, &sess);
        let (passed, marker_reason) = advisor_marker(&screen);
        if !passed {
            return Ok(Some(PipelineEvent::AdvisorG3Result {
                passed: false,
                pr_number: None,
                reason: Some(marker_reason),
            }));
        }
        let cwd_s = cwd.display().to_string();
        let push = ProcCommand::new("git")
            .args(["-C", &cwd_s, "push", "-u", "origin", &state.branch])
            .output()
            .map_err(|e| format!("git 실행 불가: {e}"))?;
        if !push.status.success() {
            return Ok(Some(PipelineEvent::AdvisorG3Result {
                passed: false,
                pr_number: None,
                reason: Some(format!(
                    "git push 실패: {}",
                    String::from_utf8_lossy(&push.stderr).trim()
                )),
            }));
        }
        let gh = ProcCommand::new("gh")
            .args(["pr", "create", "--head", &state.branch, "--fill"])
            .current_dir(&cwd)
            .output()
            .map_err(|e| format!("gh 실행 불가: {e}"))?;
        if !gh.status.success() {
            return Ok(Some(PipelineEvent::AdvisorG3Result {
                passed: false,
                pr_number: None,
                reason: Some(format!(
                    "gh pr create 실패: {}",
                    String::from_utf8_lossy(&gh.stderr).trim()
                )),
            }));
        }
        let pr_number = parse_pr_number(&String::from_utf8_lossy(&gh.stdout));
        // HARNESS-D1 — PR 번호를 얻었으면 Merge Seal을 발급해 머지 게이트가
        // `gh pr merge <num>`을 이 봉인과 1:1 결속해 검증하게 한다. 발급 실패는
        // fail-closed(pass 미보고 — 상태머신이 에스컬레이션 경로로 처리).
        if let Some(pr) = pr_number {
            if let Err(seal_err) = self.issue_merge_seal(state, &cwd, pr) {
                return Ok(Some(PipelineEvent::AdvisorG3Result {
                    passed: false,
                    pr_number: None,
                    reason: Some(format!("merge seal 발급 실패(fail-closed): {seal_err}")),
                }));
            }
        }
        Ok(Some(PipelineEvent::AdvisorG3Result {
            passed: true,
            pr_number,
            reason: None,
        }))
    }

    /// Merge Seal 조립·발급 — diff fingerprint(merge-base diff의 sha256, 실패 시 HEAD
    /// sha)와 verdict sha256을 계산해 `hook::write_merge_seal`로 저장한다.
    fn issue_merge_seal(
        &self,
        state: &PipelineState,
        cwd: &Path,
        pr_number: u64,
    ) -> Result<PathBuf, String> {
        let now = now_ms().max(0) as u64;
        let head_sha = verdict::resolve_git_head(cwd)
            .or_else(|| state.head_sha.clone())
            .unwrap_or_default();
        let cwd_s = cwd.display().to_string();
        let merge_base = ["origin/main", "main"].iter().find_map(|r| {
            git_output(cwd, &["merge-base", "HEAD", r])
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        });
        let diff_fingerprint = match merge_base {
            Some(base) => {
                let out = ProcCommand::new("git")
                    .args(["-C", &cwd_s, "diff", "--binary", &format!("{base}..HEAD")])
                    .output()
                    .map_err(|e| format!("git diff 실행 불가: {e}"))?;
                if out.status.success() {
                    dgate_core::hook::sha256_hex(&out.stdout)
                } else {
                    dgate_core::hook::sha256_hex(head_sha.as_bytes())
                }
            }
            None => dgate_core::hook::sha256_hex(head_sha.as_bytes()),
        };
        let verdict_sha256 = state.last_verdict_path.as_deref().and_then(|vp| {
            let p = if Path::new(vp).is_absolute() {
                PathBuf::from(vp)
            } else {
                self.cfg.repo_dir.join(vp)
            };
            std::fs::read(&p)
                .ok()
                .map(|bytes| dgate_core::hook::sha256_hex(&bytes))
        });
        let seal = dgate_core::hook::MergeSeal {
            schema_version: dgate_core::hook::MERGE_SEAL_SCHEMA_VERSION,
            kind: dgate_core::hook::MERGE_SEAL_KIND.to_string(),
            fork_id: state.fork_id.clone(),
            repository_root: self.cfg.repo_dir.display().to_string(),
            head_sha: head_sha.clone(),
            diff_fingerprint,
            pr_number: Some(pr_number),
            verdict_sha256,
            decision: "pass".to_string(),
            issued_at_ms: now,
            expires_at_ms: now + dgate_core::hook::ADVISOR_PASS_TTL_MS,
        };
        dgate_core::hook::write_merge_seal(&self.cfg.repo_dir, &seal)
    }

    /// 에스컬레이션 단발 알림 — stderr 출력 + `HC_TERMINAL_ID` 부모가 있으면 `hc send` 보고.
    fn notify_escalation(&self, state: &PipelineState, reason: &str) {
        let msg = format!("[pipeline] {} ESCALATED: {reason}", state.fork_id);
        eprint_line(&format!("[pipeline run] {msg}"));
        let Ok(tid) = std::env::var("HC_TERMINAL_ID") else {
            return;
        };
        let Some(info) = hc_get(&self.cfg.hc_bin, &tid) else {
            return;
        };
        let parent = info.get("parent").and_then(Value::as_str).unwrap_or("");
        if parent.is_empty() {
            return;
        }
        let _ = ProcCommand::new(&self.cfg.hc_bin)
            .args(["send", parent, &msg])
            .output();
    }
}

impl PipelineExecutor for RealPipelineExecutor {
    fn pre_coder_head(&self, state: &PipelineState) -> Option<String> {
        self.resolve_pre_coder_head(state)
    }

    fn execute(
        &mut self,
        action: &PipelineAction,
        state: &PipelineState,
    ) -> Result<Option<PipelineEvent>, String> {
        match action {
            PipelineAction::SpawnExplore {
                context_map_path, ..
            } => self.run_explore(state, context_map_path),
            PipelineAction::SpawnCoder { attempt, feedback } => {
                self.run_coder(state, *attempt, feedback.as_deref(), None)
            }
            PipelineAction::BackpropAndRespawnCoder {
                fork_id,
                verdict_path,
                attempt,
            } => {
                // `dg backprop --fork <id> --verdict-file <path>` — verdict 역귀속 후 재스폰.
                // backprop 실패는 경고만 남기고 진행한다(verdict는 이미 fail-closed 검증됨).
                let mut bp_args = vec![
                    "backprop".to_string(),
                    "--fork".to_string(),
                    fork_id.clone(),
                    "--verdict-file".to_string(),
                    verdict_path.clone(),
                ];
                if let Some(h) = &state.head_sha {
                    bp_args.push("--expected-head".to_string());
                    bp_args.push(h.clone());
                }
                match ProcCommand::new(&self.cfg.dg_bin).args(&bp_args).output() {
                    Ok(o) if !o.status.success() => eprint_line(&format!(
                        "[pipeline run] dg backprop 실패(exit {:?}): {}",
                        o.status.code(),
                        String::from_utf8_lossy(&o.stderr).trim()
                    )),
                    Err(e) => eprint_line(&format!("[pipeline run] dg backprop 실행 불가: {e}")),
                    _ => {}
                }
                self.run_coder(state, *attempt, Some("verdict rework"), Some(verdict_path))
            }
            PipelineAction::RunScopeAndFastGate { attempt, .. } => {
                self.run_scope_and_fast_gate(state, *attempt)
            }
            PipelineAction::SpawnHypothesisRedesign {
                failure_signature,
                failure_class,
                evidence_bundle_path,
                summary,
                ..
            } => self.run_hypothesis_redesign(
                state,
                failure_signature,
                *failure_class,
                evidence_bundle_path.as_deref(),
                summary.as_deref(),
            ),
            PipelineAction::SpawnVerifier { .. } => self.run_verifier(state),
            PipelineAction::SpawnAdvisorG3 { .. } => self.run_advisor_g3(state),
            PipelineAction::EmitReadyPr { .. } | PipelineAction::None => Ok(None),
            PipelineAction::WakeSubleadEscalation { reason } => {
                self.notify_escalation(state, reason);
                Ok(None)
            }
        }
    }
}

/// `dg pipeline run` 결과 — exit_code·READY_PR 신호·에스컬레이션 사유를 담는다.
#[derive(Debug)]
pub struct RunOutcome {
    pub exit_code: i32,
    pub steps: u32,
    pub final_phase: PipelinePhase,
    pub ready_pr_signal: Option<String>,
    pub escalation_reason: Option<String>,
    pub max_steps_exceeded: bool,
}

/// 결정적 러너 루프 — `위상→액션→실행→이벤트→전이→원자적 저장`을 max_steps까지 반복.
/// 종결 위상 도달 시 ReadyPr는 exit 0, Escalated/Failed는 exit 3. 스텝 소진은
/// 결정적 한계 도달로 보고 에스컬레이션 알림 후 exit 3(상태 파일은 그대로 둔다).
pub fn run_pipeline(
    mut state: PipelineState,
    state_dir: &Path,
    executor: &mut dyn PipelineExecutor,
    max_steps: u32,
) -> Result<RunOutcome, String> {
    let mut steps = 0u32;
    let mut signal: Option<String> = None;
    loop {
        if state.phase.is_terminal() {
            return Ok(RunOutcome {
                exit_code: if state.phase == PipelinePhase::ReadyPr {
                    0
                } else {
                    3
                },
                steps,
                final_phase: state.phase,
                ready_pr_signal: signal,
                escalation_reason: state.escalation_reason.clone(),
                max_steps_exceeded: false,
            });
        }
        if steps >= max_steps {
            let reason = format!("max_steps {max_steps} 초과 — 무한 루프 방지로 강제 에스컬레이션");
            let action = PipelineAction::WakeSubleadEscalation {
                reason: reason.clone(),
            };
            let _ = executor.execute(&action, &state);
            return Ok(RunOutcome {
                exit_code: 3,
                steps,
                final_phase: state.phase,
                ready_pr_signal: signal,
                escalation_reason: Some(reason),
                max_steps_exceeded: true,
            });
        }
        let action = action_for_phase(&state)?;
        if matches!(
            action,
            PipelineAction::SpawnCoder { .. } | PipelineAction::BackpropAndRespawnCoder { .. }
        ) {
            if let Some(head) = executor.pre_coder_head(&state) {
                if state.coder_base_head.as_deref() != Some(head.as_str()) {
                    state.coder_base_head = Some(head);
                    pipeline::save_state(state_dir, &state)?;
                }
            }
        }
        let event = executor.execute(&action, &state)?.ok_or_else(|| {
            format!(
                "executor가 액션 {}의 이벤트를 반환하지 않음",
                action.label()
            )
        })?;
        let (next, out_action) = pipeline::advance_pipeline(state, event);
        pipeline::save_state(state_dir, &next)?;
        steps += 1;
        state = next;
        match &out_action {
            PipelineAction::EmitReadyPr {
                pr_number,
                head_sha,
            } => {
                signal = Some(format!(
                    "READY_PR={} HEAD={} G3=PASS",
                    pr_number,
                    head_sha.as_deref().unwrap_or("unknown")
                ));
                let _ = executor.execute(&out_action, &state);
            }
            PipelineAction::WakeSubleadEscalation { .. } => {
                let _ = executor.execute(&out_action, &state);
            }
            _ => {}
        }
    }
}

/// `dg pipeline run --fork <id> [--state-dir <dir>] [--repo <dir>] [--max-steps 20]
/// [--dry-run] [--json]` — 상태 파일을 로드해 파이프라인을 자동 구동한다.
fn cmd_run(args: &ParsedArgs, json: bool) -> CmdResult {
    let fork_id = require_flag(args, "fork")?;
    let dir = state_dir(args);
    let state = pipeline::load_state(&dir, &fork_id).map_err(|e| DgError::Usage(UsageError(e)))?;
    let max_steps = parse_int_flag(args, "max-steps", RUN_DEFAULT_MAX_STEPS)?;
    if max_steps < 1 {
        return Err(DgError::Usage(UsageError(
            "--max-steps must be >= 1".to_string(),
        )));
    }
    let cfg = ExecConfig::from_args(args);

    // --dry-run — 외부 프로세스 0회: 현재 위상의 예정 명령 목록만 출력하고 종료.
    if bool_flag(args, "dry-run") {
        if state.phase.is_terminal() {
            emit(
                json,
                format!(
                    "[pipeline run] {fork_id} — 이미 종결 위상 {}",
                    state.phase.as_str()
                ),
                &json!({
                    "action": "run",
                    "dry_run": true,
                    "fork_id": fork_id,
                    "phase": state.phase.as_str(),
                    "commands": Vec::<Vec<String>>::new(),
                }),
            );
            return Ok(0);
        }
        let action = action_for_phase(&state).map_err(|e| DgError::Usage(UsageError(e)))?;
        let commands = plan_commands(&action, &state, &cfg);
        let mut human = format!(
            "[pipeline run] {fork_id} dry-run — {} (action={})",
            state.phase.as_str(),
            action.label()
        );
        for c in &commands {
            human.push_str(&format!("\n  $ {}", c.join(" ")));
        }
        emit(
            json,
            human,
            &json!({
                "action": "run",
                "dry_run": true,
                "fork_id": fork_id,
                "phase": state.phase.as_str(),
                "planned_action": action,
                "commands": commands,
            }),
        );
        return Ok(0);
    }

    let mut executor = RealPipelineExecutor::new(cfg);
    let db_opt = db_flag(args);
    match run_pipeline(state, &dir, &mut executor, max_steps as u32) {
        Ok(outcome) => {
            if let Ok(final_state) = pipeline::load_state(&dir, &fork_id) {
                mirror_pipeline_state_to_db(db_opt.as_deref(), &final_state);
            }
            let mut human = format!(
                "[pipeline run] {fork_id} → {} steps={}",
                outcome.final_phase.as_str(),
                outcome.steps
            );
            if let Some(sig) = &outcome.ready_pr_signal {
                human.push_str(&format!("\n{sig}"));
            }
            if let Some(r) = &outcome.escalation_reason {
                human.push_str(&format!("\nESCALATED: {r}"));
            }
            emit(
                json,
                human,
                &json!({
                    "action": "run",
                    "fork_id": fork_id,
                    "final_phase": outcome.final_phase.as_str(),
                    "steps": outcome.steps,
                    "exit_code": outcome.exit_code,
                    "ready_pr_signal": outcome.ready_pr_signal,
                    "escalation_reason": outcome.escalation_reason,
                    "max_steps_exceeded": outcome.max_steps_exceeded,
                }),
            );
            Ok(outcome.exit_code)
        }
        Err(e) => {
            emit(
                json,
                format!("[pipeline run] {fork_id} 실행 오류: {e}"),
                &json!({
                    "action": "run",
                    "fork_id": fork_id,
                    "errors": [e],
                }),
            );
            Ok(1)
        }
    }
}

#[cfg(test)]
mod run_tests {
    use super::*;
    use std::collections::VecDeque;

    use dgate_core::pipeline::{self, PipelineTransition};
    use dgate_core::verdict::VerdictDecision;

    /// 스크립트된 이벤트 큐 + 호출 기록 Mock 실행기 — 외부 프로세스 없이
    /// 전체 루프(`Init → … → ReadyPr`/`Escalated` 탈출)를 결정적으로 검증한다.
    struct MockExecutor {
        calls: Vec<String>,
        events: VecDeque<PipelineEvent>,
    }

    impl MockExecutor {
        fn new(events: Vec<PipelineEvent>) -> Self {
            Self {
                calls: Vec::new(),
                events: events.into(),
            }
        }
        fn count(&self, label: &str) -> usize {
            self.calls.iter().filter(|c| c.as_str() == label).count()
        }
    }

    impl PipelineExecutor for MockExecutor {
        fn execute(
            &mut self,
            action: &PipelineAction,
            _state: &PipelineState,
        ) -> Result<Option<PipelineEvent>, String> {
            self.calls.push(action.label().to_string());
            Ok(self.events.pop_front())
        }
    }

    fn tmp_state_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("dg-run-test-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    fn init_state(fork: &str, max_reworks: u32) -> PipelineState {
        pipeline::init_pipeline(&PipelineInit {
            fork_id: fork.to_string(),
            run_id: None,
            brief_path: ".herdr/briefs/t.md".to_string(),
            worktree_path: Some("/tmp/wt".to_string()),
            branch: "feat/t".to_string(),
            scope_glob: None,
            max_reworks,
            coder_model: "codex-gpt5".to_string(),
            verifier_model: "glm-5.3".to_string(),
            with_explore: false,
            explore_model: None,
            explore_skip_reason: None,
        })
        .0
    }

    fn coder_ok() -> PipelineEvent {
        PipelineEvent::CoderExited {
            exit_code: 0,
            head_sha: Some("abc1234".to_string()),
            stalled: false,
        }
    }

    fn verdict(d: VerdictDecision) -> PipelineEvent {
        PipelineEvent::VerdictReceived {
            decision: d,
            verdict_path: ".herdr/verify/fk_r-verdict.json".to_string(),
            failure_class: None,
            failure_signature: None,
            failure_target: Some(format!("verdict {} failure", d.as_str())),
        }
    }

    fn scope_ok() -> PipelineEvent {
        PipelineEvent::ScopeAndFastGateCompleted {
            passed: true,
            head_sha: Some("abc1234".to_string()),
            fast_gate_status: FastGateStatus::SkippedNotConfigured,
            evidence_bundle: None,
            failure_class: None,
            failure_signature: None,
            summary: None,
        }
    }

    // 1) 정상 완주 — Init→Coder(0)→Verifier(Pass)→G3(Pass,PR=77)→ReadyPr, exit 0 + READY_PR 신호
    #[test]
    fn run_happy_path_ready_pr() {
        let dir = tmp_state_dir("happy");
        let state = init_state("fk_r", 2);
        let mut mock = MockExecutor::new(vec![
            coder_ok(),
            scope_ok(),
            verdict(VerdictDecision::Pass),
            PipelineEvent::AdvisorG3Result {
                passed: true,
                pr_number: Some(77),
                reason: None,
            },
        ]);
        let outcome = run_pipeline(state, &dir, &mut mock, 20).unwrap();
        assert_eq!(outcome.exit_code, 0);
        assert_eq!(outcome.final_phase, PipelinePhase::ReadyPr);
        assert_eq!(
            outcome.ready_pr_signal.as_deref(),
            Some("READY_PR=77 HEAD=abc1234 G3=PASS")
        );
        assert_eq!(
            mock.calls,
            vec![
                "spawn_coder",
                "run_scope_and_fast_gate",
                "spawn_verifier",
                "spawn_advisor_g3",
                "emit_ready_pr",
            ]
        );
        // 매 스텝 영속화 — 마지막 상태 파일이 ready_pr
        let saved = pipeline::load_state(&dir, "fk_r").unwrap();
        assert_eq!(saved.phase, PipelinePhase::ReadyPr);
        assert_eq!(saved.pr_number, Some(77));
        std::fs::remove_dir_all(&dir).ok();
    }

    // 2) 1회 rework 후 2회차 PASS 완주 — backprop 호출 정확히 1회
    #[test]
    fn run_rework_once_then_pass() {
        let dir = tmp_state_dir("rework");
        let state = init_state("fk_r", 2);
        let mut mock = MockExecutor::new(vec![
            coder_ok(),
            scope_ok(),
            verdict(VerdictDecision::Rework),
            coder_ok(),
            scope_ok(),
            verdict(VerdictDecision::Pass),
            PipelineEvent::AdvisorG3Result {
                passed: true,
                pr_number: Some(7),
                reason: None,
            },
        ]);
        let outcome = run_pipeline(state, &dir, &mut mock, 20).unwrap();
        assert_eq!(outcome.exit_code, 0);
        assert_eq!(mock.count("backprop_and_respawn_coder"), 1);
        assert_eq!(mock.count("spawn_coder"), 1);
        assert_eq!(mock.count("spawn_verifier"), 2);
        let saved = pipeline::load_state(&dir, "fk_r").unwrap();
        assert_eq!(saved.attempt, 1);
        std::fs::remove_dir_all(&dir).ok();
    }

    // 3) rework 예산 소진 → Escalated + WakeSubleadEscalation 호출 + exit 3
    #[test]
    fn run_rework_budget_exhausted_escalates() {
        let dir = tmp_state_dir("esc");
        let state = init_state("fk_r", 1); // max_reworks=1
        let mut mock = MockExecutor::new(vec![
            coder_ok(),
            scope_ok(),
            verdict(VerdictDecision::Rework), // attempt 1 → backprop 재스폰
            coder_ok(),
            scope_ok(),
            verdict(VerdictDecision::Fail), // 예산 소진 → escalate
        ]);
        let outcome = run_pipeline(state, &dir, &mut mock, 20).unwrap();
        assert_eq!(outcome.exit_code, 3);
        assert_eq!(outcome.final_phase, PipelinePhase::Escalated);
        assert_eq!(mock.count("backprop_and_respawn_coder"), 1);
        assert_eq!(mock.count("wake_sublead_escalation"), 1);
        assert!(outcome.escalation_reason.is_some());
        std::fs::remove_dir_all(&dir).ok();
    }

    // 4) --dry-run — 외부 프로세스 0회(plan_commands는 순수 빌더, executor 미호출) +
    //    예정 명령 리스트(hc run/wait/get·dg backprop·dg wrap·devin·pi·gh pr create) 반환
    #[test]
    fn run_dry_run_lists_commands_without_spawning() {
        let cfg = ExecConfig {
            hc_bin: "hc".to_string(),
            dg_bin: "dg".to_string(),
            repo_dir: PathBuf::from("/repo"),
        };
        // coder_running — hc run(dg wrap + devin … </dev/null) + hc wait/get + git rev-parse
        let state = init_state("fk_r", 2);
        let action = action_for_phase(&state).unwrap();
        assert!(matches!(
            action,
            PipelineAction::SpawnCoder { attempt: 0, .. }
        ));
        let cmds = plan_commands(&action, &state, &cfg);
        let joined = cmds
            .iter()
            .map(|c| c.join(" "))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(cmds.iter().any(|c| c[0] == "hc" && c[1] == "run"));
        assert!(
            joined.contains("dg wrap") || joined.contains("dg\" wrap") || joined.contains(" wrap ")
        );
        let stdin_redir = if cfg!(windows) { "< NUL" } else { "</dev/null" };
        assert!(joined.contains("devin") && joined.contains(stdin_redir));
        assert!(joined.contains("로컬 git commit까지 완료하라"));
        assert!(!joined.contains("git commit/push는 금지"));
        assert!(cmds.iter().any(|c| c[0] == "hc" && c[1] == "wait"));
        assert!(cmds
            .iter()
            .any(|c| c[0] == "git" && c.join(" ").contains("rev-parse")));

        // verifier_running — dg wrap --role verifier + pi --model <verifier_model>
        let mut s2 = state.clone();
        s2.phase = PipelinePhase::VerifierRunning;
        s2.history.push(PipelineTransition {
            from: PipelinePhase::CoderRunning,
            event: "coder_exited".to_string(),
            to: PipelinePhase::VerifierRunning,
            action: "spawn_verifier".to_string(),
            note: None,
            ts_ms: None,
        });
        let action = action_for_phase(&s2).unwrap();
        let cmds = plan_commands(&action, &s2, &cfg);
        let joined = cmds
            .iter()
            .map(|c| c.join(" "))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("--role verifier"));
        assert!(joined.contains("--tool-class file_read"));
        assert!(!joined.contains("--fork fk_r"));
        assert!(joined.contains("--parent-fork fk_r"));
        assert!(joined.contains("glm-5.3"));
        assert!(joined.contains("--no-session"));
        assert!(joined.contains("--no-skills"));
        assert!(joined.contains("--mode json") || joined.contains("--mode' 'json"));
        assert!(joined.contains("-p"));
        assert!(joined.contains("PI_CODING_AGENT_DIR="));
        assert!(!joined.contains("--no-approve"));

        // advisor_g3_running — dg wrap --role advisor + gh pr create 계획 포함
        let mut s3 = state.clone();
        s3.phase = PipelinePhase::AdvisorG3Running;
        let action = action_for_phase(&s3).unwrap();
        let cmds = plan_commands(&action, &s3, &cfg);
        let joined = cmds
            .iter()
            .map(|c| c.join(" "))
            .collect::<Vec<_>>()
            .join("\n");
        assert!(joined.contains("--role advisor"));
        assert!(joined.contains("--tool-class file_read"));
        assert!(!joined.contains("--fork fk_r"));
        assert!(joined.contains("--parent-fork fk_r"));
        assert!(cmds
            .iter()
            .any(|c| c[0] == "gh" && c.join(" ").contains("pr create")));

        // backprop 경유 rework_pending — dg backprop --verdict-file 선행, rework 코더는 닫힌 루트 --fork 미재사용
        let mut s4 = state.clone();
        s4.phase = PipelinePhase::ReworkPending;
        s4.attempt = 1;
        s4.last_verdict_path = Some(".herdr/verify/fk_r-verdict.json".to_string());
        s4.history.push(PipelineTransition {
            from: PipelinePhase::VerifierRunning,
            event: "verdict_received".to_string(),
            to: PipelinePhase::ReworkPending,
            action: "backprop_and_respawn_coder".to_string(),
            note: None,
            ts_ms: None,
        });
        let action = action_for_phase(&s4).unwrap();
        assert!(matches!(
            action,
            PipelineAction::BackpropAndRespawnCoder { attempt: 1, .. }
        ));
        let cmds = plan_commands(&action, &s4, &cfg);
        assert_eq!(cmds[0][0], "dg");
        assert_eq!(cmds[0][1], "backprop");
        assert!(cmds[0].join(" ").contains("--verdict-file"));
        assert!(!cmds[1].join(" ").contains("--fork fk_r"));
        assert!(cmds[1].join(" ").contains("--parent-fork fk_r"));
    }

    // 부록) 유틸 — 세션명 계약·마커·PR 번호 파싱
    #[test]
    fn run_helpers() {
        assert_eq!(
            session_name("coder", "fk_abc123", Some(0)),
            "coder-fk_abc123-a0"
        );
        let long = session_name("verifier", "FK_Upper.Case/Slug", Some(2));
        assert!(
            long.len() <= 32
                && long
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        );

        let (pass, _) = advisor_marker("log… [advisor:pass] done");
        assert!(pass);
        let (fail, reason) = advisor_marker("[advisor:challenge: P0 보안 문제]");
        assert!(!fail && reason.contains("P0 보안 문제"));
        let (none, reason) = advisor_marker("no marker");
        assert!(!none && reason.contains("마커 없음"));

        assert_eq!(
            parse_pr_number("Creating pull request\nhttps://github.com/o/r/pull/77\n"),
            Some(77)
        );
        assert_eq!(parse_pr_number("no url"), None);
    }

    // Windows 스폰 분기 — is_windows 플래그로 양 OS argv를 macOS에서 검증한다.
    // Unix 경로는 기존 계약(sh -c exec env … </dev/null) 불변, Windows 경로는
    // cmd /C + set env + < NUL이며 sh//dev/null 의존이 없어야 한다.
    #[test]
    fn wrap_inner_command_os_branch() {
        let inner = vec![
            "devin".to_string(),
            "--permission-mode".to_string(),
            "dangerous".to_string(),
            "-p".to_string(),
            "브리프 파일 x.md 를 읽고 구현하라".to_string(),
        ];

        // is_windows=false — 기존 Unix 계약 보존
        let u = wrap_inner_command(false, "coder", &inner);
        assert_eq!(u.len(), 3);
        assert_eq!(u[0], "sh");
        assert_eq!(u[1], "-c");
        assert!(u[2].contains("HERDR_ROLE=coder"));
        assert!(u[2].contains("HERDR_DELEGATE_MODE=hc"));
        assert!(u[2].ends_with("</dev/null"));
        assert!(u[2].starts_with("exec env "));
        assert!(u[2].contains("devin"));

        // is_windows=true — cmd /C + set env + < NUL, sh//dev/null 미포함
        let w = wrap_inner_command(true, "verifier", &inner);
        assert_eq!(w[0], "cmd");
        assert_eq!(w[1], "/C");
        assert!(!w.iter().any(|a| a == "sh"));
        assert!(!w.join(" ").contains("/dev/null"));
        // set `VAR=v&&`는 `&&` 앞 공백이 env 값에 섞이지 않도록 한 토큰이어야 한다.
        assert!(w.iter().any(|a| a == "HERDR_ROLE=verifier&&"));
        assert!(w.iter().any(|a| a == "HERDR_DELEGATE_MODE=hc&&"));
        assert!(w.join(" ").contains("< NUL"));
        // 내부 워커 argv는 뒤쪽에 그대로 이어진다(공백 인자는 Rust 인용으로 묶인다).
        let pos = w.iter().position(|a| a == "devin").unwrap();
        assert_eq!(
            &w[pos..],
            [
                "devin",
                "--permission-mode",
                "dangerous",
                "-p",
                "브리프 파일 x.md 를 읽고 구현하라",
                "<",
                "NUL"
            ]
        );
    }

    // cmd /C 메타문자 이스케이프 — 공백·인용 없는 인자만 `^`로 보호하고,
    // 공백/인용/빈 인자는 Rust 인용 계층에 맡긴다.
    #[test]
    fn cmd_escape_token_metachars() {
        assert_eq!(cmd_escape_token("a&b"), "a^&b");
        assert_eq!(cmd_escape_token("x|y"), "x^|y");
        assert_eq!(cmd_escape_token("a<b>c"), "a^<b^>c");
        assert_eq!(cmd_escape_token("x^y"), "x^^y");
        // 공백이 있으면 Rust가 "…"로 감싸므로 ^ 이스케이프를 넣으면 오히려 리터럴 ^가 샌다.
        assert_eq!(cmd_escape_token("a & b"), "a & b");
        assert_eq!(cmd_escape_token("a\"b"), "a\"b");
        assert_eq!(cmd_escape_token(""), "");
        assert_eq!(cmd_escape_token("vendor/model-pro"), "vendor/model-pro");
    }

    #[test]
    fn explore_commands_are_readonly_and_coder_prompt_injects_context_map() {
        let (mut state, action) = pipeline::init_pipeline(&PipelineInit {
            fork_id: "fk_exp1".to_string(),
            run_id: None,
            brief_path: ".herdr/briefs/ux.md".to_string(),
            worktree_path: Some("/tmp/wt-ux".to_string()),
            branch: "feat/ux".to_string(),
            scope_glob: None,
            max_reworks: 2,
            coder_model: "coder-pro".to_string(),
            verifier_model: "fast-flash".to_string(),
            with_explore: true,
            explore_model: Some("fast-flash".to_string()),
            explore_skip_reason: None,
        });
        assert_eq!(state.phase, PipelinePhase::ExploreRunning);
        let cfg = ExecConfig {
            hc_bin: "hc".to_string(),
            dg_bin: "dg".to_string(),
            repo_dir: PathBuf::from("/tmp/repo"),
        };
        let cmds = plan_commands(&action, &state, &cfg);
        assert_eq!(cmds.len(), 4);
        let joined = cmds[0].join(" ");
        assert!(joined.contains("--parent-fork fk_exp1"));
        assert!(joined.contains("--tools") && joined.contains("read,grep,find,ls"));
        assert!(joined.contains("--exclude-tools") && joined.contains("edit,write"));
        assert!(joined.contains("--max-ms 300000"));

        state.context_map_path = Some(".herdr/context/fk_exp1-map.md".to_string());
        let cp = coder_prompt(&state, 0, None, None);
        assert!(cp.contains(".herdr/context/fk_exp1-map.md"));
        assert!(cp.contains("파일·줄번호 앵커"));
    }

    // ---------- HARNESS-D1: advisor 마커·클린룸·codex 가드·스코프 게이트 ----------

    #[test]
    fn advisor_marker_ignores_prompt_echo_and_uses_last_marker() {
        // 프롬프트 에코(두 마커를 동시에 나열한 지시문)는 판정이 아니다
        let echo = "판정은 마커 하나만 출력하라: [advisor:pass] 또는 [advisor:challenge:<이유>]";
        let (none, reason) = advisor_marker(echo);
        assert!(
            !none && reason.contains("마커 없음"),
            "에코만 있으면 미검출: {reason}"
        );
        // 에코 뒤 실제 마커 — pass 승리
        let (pass, _) = advisor_marker(&format!("{echo}\n…검토…\n[advisor:pass]"));
        assert!(pass);
        // 에코+pass 뒤 늦은 challenge — 마지막 유효 마커 우선
        let (fail, reason) = advisor_marker(&format!(
            "{echo}\n[advisor:pass]\n[advisor:challenge: P0 문제]"
        ));
        assert!(!fail && reason.contains("P0 문제"));
        // challenge 뒤 늦은 pass도 마지막 우선
        let (pass2, _) = advisor_marker("[advisor:challenge: 이슈]\n[advisor:pass]");
        assert!(pass2);
    }

    #[test]
    fn apply_clean_room_flags_inserts_missing_flags_before_prompt() {
        use dgate_core::roster::WorkerCliKind;
        // Pi — `--no-skills` 누락을 `-p`(프롬프트 플래그) 앞에 삽입, 프롬프트는 끝에 그대로
        let pi = vec![
            "pi".to_string(),
            "--no-session".into(),
            "--no-extensions".into(),
            "--no-mcp".into(),
            "-p".into(),
            "PROMPT".into(),
        ];
        let out = apply_clean_room_flags(WorkerCliKind::Pi, "verifier", pi);
        assert_eq!(
            out,
            vec![
                "pi",
                "--no-session",
                "--no-extensions",
                "--no-mcp",
                "--no-skills",
                "-p",
                "PROMPT"
            ]
        );
        // 이미 전부 있으면 멱등(중복 주입 없음)
        assert_eq!(
            apply_clean_room_flags(WorkerCliKind::Pi, "verifier", out.clone()),
            out
        );

        // 트레일링 위치 인자(= 프롬프트) 경로 — build_worker_command 산출 형태
        let pi_tail = vec![
            "pi".to_string(),
            "--no-extensions".into(),
            "--no-mcp".into(),
            "--no-approve".into(),
            "PROMPT".into(),
        ];
        let out2 = apply_clean_room_flags(WorkerCliKind::Pi, "verifier", pi_tail);
        assert_eq!(out2.last().unwrap(), "PROMPT", "프롬프트는 마지막 그대로");
        let before_prompt = &out2[..out2.len() - 1];
        assert!(before_prompt.contains(&"--no-session".to_string()));
        assert!(before_prompt.contains(&"--no-skills".to_string()));

        // Claude — `--setting-sources user` 쌍 + advisor 도구 차단(쌍), 전부 -p 앞
        let claude = vec![
            "claude".to_string(),
            "--model".into(),
            "m1".into(),
            "-p".into(),
            "PROMPT".into(),
        ];
        let out3 = apply_clean_room_flags(WorkerCliKind::Claude, "advisor", claude);
        let p = out3.iter().position(|a| a == "-p").unwrap();
        assert!(out3[..p]
            .windows(2)
            .any(|w| w[0] == "--setting-sources" && w[1] == "user"));
        assert!(out3[..p].windows(2).any(|w| w[0] == "--disallowedTools"
            && w[1] == "Bash,Write,Edit,NotebookEdit,WebFetch,WebSearch"));
        assert_eq!(out3.last().unwrap(), "PROMPT");
        // verifier는 도구 차단 없음(설정 소스만)
        let claude2 = vec!["claude".to_string(), "-p".into(), "PROMPT".into()];
        let out4 = apply_clean_room_flags(WorkerCliKind::Claude, "verifier", claude2);
        assert!(!out4.iter().any(|a| a == "--disallowedTools"));
        assert!(out4.iter().any(|a| a == "--setting-sources"));

        // Codex — `-s read-only` 쌍 + 문서 0바이트·사용자 설정 무시, 트레일링 프롬프트 앞
        let codex = vec![
            "codex".to_string(),
            "exec".into(),
            "-m".into(),
            "gpt".into(),
            "PROMPT".into(),
        ];
        let out5 = apply_clean_room_flags(WorkerCliKind::Codex, "verifier", codex);
        assert_eq!(out5.last().unwrap(), "PROMPT");
        let before5 = &out5[..out5.len() - 1];
        assert!(before5
            .windows(2)
            .any(|w| w[0] == "-s" && w[1] == "read-only"));
        assert!(before5
            .windows(2)
            .any(|w| w[0] == "-c" && w[1] == "project_doc_max_bytes=0"));
        assert!(before5.contains(&"--ignore-user-config".to_string()));
        // 이미 `-s read-only` 쌍이 있으면 중복 없음
        let codex2 = vec![
            "codex".to_string(),
            "exec".into(),
            "-s".into(),
            "read-only".into(),
            "PROMPT".into(),
        ];
        let out6 = apply_clean_room_flags(WorkerCliKind::Codex, "verifier", codex2);
        assert_eq!(out6.iter().filter(|a| *a == "read-only").count(), 1);
        assert_eq!(out6.last().unwrap(), "PROMPT");
    }

    #[test]
    fn clean_room_flag_value_pairs_are_separate_argv_elements() {
        use dgate_core::roster::WorkerCliKind;
        // P1-2 — 값 짝 플래그는 반드시 (플래그, 값) 두 개의 독립 argv 요소로 삽입된다.
        // `-c project_doc_max_bytes=0`처럼 스페이스로 접착된 단일 토큰은 금지.
        let codex = vec!["codex".to_string(), "exec".into(), "PROMPT".into()];
        let argv = apply_clean_room_flags(WorkerCliKind::Codex, "verifier", codex);
        assert!(
            argv.windows(2)
                .any(|w| w[0] == "-c" && w[1] == "project_doc_max_bytes=0"),
            "(-c, project_doc_max_bytes=0) 인접 쌍 필요: {argv:?}"
        );
        assert!(
            argv.windows(2).any(|w| w[0] == "-s" && w[1] == "read-only"),
            "{argv:?}"
        );
        assert!(
            !argv
                .iter()
                .any(|a| a.starts_with("-c ") || a.starts_with("-s ")),
            "스페이스 접착 단일 토큰 금지: {argv:?}"
        );
        // 멱등 — 이미 쌍이 있으면 중복 주입 없음
        assert_eq!(
            apply_clean_room_flags(WorkerCliKind::Codex, "verifier", argv.clone()),
            argv
        );

        // Claude — 설정 소스·advisor 도구 차단 목록도 각각 (플래그, 값) 쌍
        let claude = vec!["claude".to_string(), "-p".into(), "PROMPT".into()];
        let argv2 = apply_clean_room_flags(WorkerCliKind::Claude, "advisor", claude);
        assert!(
            argv2
                .windows(2)
                .any(|w| w[0] == "--setting-sources" && w[1] == "user"),
            "{argv2:?}"
        );
        assert!(
            argv2.windows(2).any(|w| w[0] == "--disallowedTools"
                && w[1] == "Bash,Write,Edit,NotebookEdit,WebFetch,WebSearch"),
            "{argv2:?}"
        );
        assert!(
            !argv2
                .iter()
                .any(|a| a.starts_with("-c ") || a.starts_with("-s ")),
            "{argv2:?}"
        );
    }

    #[test]
    fn codex_route_guard_config_matrix() {
        let dir = std::env::temp_dir().join(format!("dg-codex-rg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let home = dir.join("codex-home");
        std::fs::create_dir_all(&home).unwrap();
        // 파일 부재 → 통과(기본 openai 라우팅)
        assert!(codex_route_guard(Some(&home)).is_ok());
        assert_eq!(
            codex_config_path(Some(&home)).unwrap(),
            home.join("config.toml"),
            "경로 해석"
        );
        // 기본 openai → 통과
        std::fs::write(
            home.join("config.toml"),
            "model = \"gpt-5\"\nmodel_provider = \"openai\"\n",
        )
        .unwrap();
        assert!(codex_route_guard(Some(&home)).is_ok());
        // 주석은 무시
        std::fs::write(
            home.join("config.toml"),
            "# model_provider = \"custom\"\n# [model_providers.x]\n",
        )
        .unwrap();
        assert!(codex_route_guard(Some(&home)).is_ok());
        // 커스텀 provider → fail-closed
        for bad in [
            "model_provider = \"custom-gateway\"\n",
            "[model_providers.gateway]\nbase_url = \"https://gw\"\n",
            "openai_base_url = \"https://proxy\"\n",
            "chatgpt_base_url = \"https://proxy\"\n",
        ] {
            std::fs::write(home.join("config.toml"), bad).unwrap();
            let err = codex_route_guard(Some(&home)).unwrap_err();
            assert!(
                err.contains("[Guard] codex_route_guard"),
                "설정 {bad:?} → 가드 에러: {err}"
            );
        }
        // 파일이 있는데 읽을 수 없음(경로 충돌) → fail-closed
        let bad_home = dir.join("bad-home");
        std::fs::create_dir_all(bad_home.join("config.toml")).unwrap();
        assert!(
            codex_route_guard(Some(&bad_home)).is_err(),
            "읽기 실패는 폐쇄"
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn codex_route_guard_home_fallback() {
        // HOME/USERPROFILE 폴백 — env 조작은 뮤텍스로 직렬화한다(다른 테스트의 env 읽기와 경쟁 방지)
        static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _g = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = std::env::temp_dir().join(format!("dg-codex-fb-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let fake_home = dir.join("fake-home");
        std::fs::create_dir_all(fake_home.join(".codex")).unwrap();
        std::fs::write(
            fake_home.join(".codex/config.toml"),
            "model_provider = \"custom\"\n",
        )
        .unwrap();
        let prev_home = std::env::var_os("HOME");
        let prev_profile = std::env::var_os("USERPROFILE");
        std::env::set_var("HOME", &fake_home);
        assert!(
            codex_route_guard(None).is_err(),
            "HOME 폴백으로 커스텀 provider 검출"
        );
        assert_eq!(
            codex_config_path(None).unwrap(),
            fake_home.join(".codex/config.toml"),
            "HOME 폴백 경로"
        );
        // 깨끗한 설정 → 통과
        std::fs::write(fake_home.join(".codex/config.toml"), "model = \"gpt\"\n").unwrap();
        assert!(codex_route_guard(None).is_ok());
        // USERPROFILE 폴백 — HOME이 없을 때
        std::env::remove_var("HOME");
        std::env::set_var("USERPROFILE", &fake_home);
        std::fs::write(
            fake_home.join(".codex/config.toml"),
            "chatgpt_base_url = \"https://x\"\n",
        )
        .unwrap();
        assert!(
            codex_route_guard(None).is_err(),
            "USERPROFILE 폴백으로 재라우팅 검출"
        );
        match prev_home {
            Some(v) => std::env::set_var("HOME", v),
            None => std::env::remove_var("HOME"),
        }
        match prev_profile {
            Some(v) => std::env::set_var("USERPROFILE", v),
            None => std::env::remove_var("USERPROFILE"),
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn wrap_inner_command_reviewer_isolation() {
        let pi_inner = vec![
            "pi".to_string(),
            "-p".to_string(),
            "review prompt".to_string(),
        ];
        // advisor — HERDR_READONLY + 부모 중첩/프록시 스크럽 + pi 에이전트 디렉터리
        let u = wrap_inner_command(false, "advisor", &pi_inner);
        assert_eq!(u.len(), 3);
        assert!(u[2].contains("HERDR_READONLY=1"), "{}", u[2]);
        assert!(
            u[2].contains("-u CLAUDECODE -u OPENAI_BASE_URL"),
            "{}",
            u[2]
        );
        assert!(u[2].contains("PI_CODING_AGENT_DIR="), "{}", u[2]);
        assert!(u[2].ends_with("</dev/null"));
        assert!(u[2].starts_with("exec env -u CLAUDECODE"));
        // verifier — verdict 파일을 써야 하므로 HERDR_READONLY 금지(스크럽·PI 디렉터리는 적용)
        let uv = wrap_inner_command(false, "verifier", &pi_inner);
        assert!(!uv[2].contains("HERDR_READONLY"), "{}", uv[2]);
        assert!(uv[2].contains("-u CLAUDECODE -u OPENAI_BASE_URL"));
        assert!(uv[2].contains("PI_CODING_AGENT_DIR="));
        // explore — 읽기전용 탐색도 격리
        let ue = wrap_inner_command(false, "explore", &pi_inner);
        assert!(ue[2].contains("HERDR_READONLY=1"));
        // coder — 기존 계약 불변(격리 없음)
        let uc = wrap_inner_command(false, "coder", &pi_inner);
        assert!(uc[2].starts_with("exec env "));
        assert!(!uc[2].contains("HERDR_READONLY"));
        assert!(!uc[2].contains("-u CLAUDECODE"));
        assert!(!uc[2].contains("PI_CODING_AGENT_DIR"));
        // Windows 분기 — `set` 토큰 형태
        let w = wrap_inner_command(true, "advisor", &pi_inner);
        assert!(w.iter().any(|a| a == "HERDR_READONLY=1&&"));
        assert!(w.iter().any(|a| a == "CLAUDECODE=&&"));
        assert!(w.iter().any(|a| a == "OPENAI_BASE_URL=&&"));
        assert!(w.iter().any(|a| a.contains("PI_CODING_AGENT_DIR=")));
        assert!(w.join(" ").contains("< NUL"));
        let wv = wrap_inner_command(true, "verifier", &pi_inner);
        assert!(
            !wv.iter().any(|a| a.contains("HERDR_READONLY")),
            "verifier는 절대 readonly 아님"
        );
        assert!(wv.iter().any(|a| a == "CLAUDECODE=&&"));
        // pi가 아닌 verifier 워커(claude)는 PI 디렉터리 없음
        let claude_inner = vec!["claude".to_string(), "-p".to_string(), "x".to_string()];
        let uvc = wrap_inner_command(false, "verifier", &claude_inner);
        assert!(!uvc[2].contains("PI_CODING_AGENT_DIR="));
        assert!(uvc[2].contains("-u CLAUDECODE"));
    }

    // ---------- ScopeGate 프리커밋 (실 git 저장소 통합 검증) ----------

    fn git_repo(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dg-sg-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let s = dir.display().to_string();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@t.t"],
            vec!["config", "user.name", "t"],
            vec!["commit", "--allow-empty", "-q", "-m", "init"],
        ] {
            let out = ProcCommand::new("git")
                .arg("-C")
                .arg(&s)
                .args(&args)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "git {:?} 실패: {}",
                args,
                String::from_utf8_lossy(&out.stderr)
            );
        }
        dir
    }

    fn git_run(repo: &Path, args: &[&str]) {
        let out = ProcCommand::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {:?} 실패: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn sg_state(scope: Option<&str>) -> PipelineState {
        pipeline::init_pipeline(&PipelineInit {
            fork_id: "fk_sg".to_string(),
            run_id: None,
            brief_path: ".herdr/briefs/t.md".to_string(),
            worktree_path: None,
            branch: "feat/sg".to_string(),
            scope_glob: scope.map(str::to_string),
            max_reworks: 2,
            coder_model: "m".to_string(),
            verifier_model: "v".to_string(),
            with_explore: false,
            explore_model: None,
            explore_skip_reason: None,
        })
        .0
    }

    #[test]
    fn enforce_scope_gate_commits_only_in_scope_paths() {
        let repo = git_repo("ok");
        let state = sg_state(Some("src/**"));
        // 코더가 만든 변경 — in-scope 신규 파일 + .herdr 컨텍스트 맵(스테이징·카운트 제외)
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/a.rs"), "fn a() {}\n").unwrap();
        std::fs::create_dir_all(repo.join(".herdr/context")).unwrap();
        std::fs::write(repo.join(".herdr/context/fk_sg-map.md"), "# map\n").unwrap();
        let pre_head = verdict::resolve_git_head(&repo);
        let res = enforce_scope_gate_and_commit(&repo, &repo, &state, pre_head.as_deref()).unwrap();
        assert!(res.is_some(), "커밋 생성");
        // 커밋 내용 — src/a.rs만(.herdr 산출물은 git add 대상이 아니다)
        let show = git_output(&repo, &["show", "--name-only", "--pretty=format:", "HEAD"]).unwrap();
        let committed: Vec<&str> = show.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(
            committed,
            vec!["src/a.rs"],
            "명시적 경로 스테이징: {committed:?}"
        );
        // 스테이징 잔여는 .herdr 미트래킹뿐
        let st = git_output(&repo, &["status", "--porcelain"]).unwrap();
        assert!(
            st.lines().all(|l| l.contains(".herdr")),
            ".herdr만 미스테이징: {st}"
        );
        // 재실행 — 클린(스테이징 가능 없음)이면 Ok(None)
        let res2 = enforce_scope_gate_and_commit(&repo, &repo, &state, res.as_deref()).unwrap();
        assert_eq!(res2, None);
        std::fs::remove_dir_all(&repo).ok();
    }

    #[test]
    fn enforce_scope_gate_blocks_out_of_scope_without_committing() {
        let repo = git_repo("block");
        let state = sg_state(Some("src/**"));
        // 도메인 밖 파일 — 커밋 없이 차단
        std::fs::create_dir_all(repo.join("docs")).unwrap();
        std::fs::write(repo.join("docs/x.md"), "notes\n").unwrap();
        let pre_head = verdict::resolve_git_head(&repo);
        let err =
            enforce_scope_gate_and_commit(&repo, &repo, &state, pre_head.as_deref()).unwrap_err();
        assert!(err.starts_with("[Guard] scope_gate blocked"), "{err}");
        assert!(err.contains("\nFix: "), "2행 가드: {err}");
        // git add/commit 0회 — HEAD 불변·파일 미스테이징
        assert_eq!(verdict::resolve_git_head(&repo), pre_head, "커밋 없음");
        let st = git_output(&repo, &["status", "--porcelain"]).unwrap();
        assert!(st.contains("docs"), "차단 시 스테이징 없음: {st}");
        // 위반 파일 제거 → 통과
        std::fs::remove_file(repo.join("docs/x.md")).unwrap();
        let res = enforce_scope_gate_and_commit(&repo, &repo, &state, pre_head.as_deref()).unwrap();
        assert_eq!(res, None, "더 이상 스테이징할 것이 없음");
        std::fs::remove_dir_all(&repo).ok();
    }

    #[test]
    fn enforce_scope_gate_scans_committed_diff_and_untracked_content() {
        // (a) 코더가 이미 커밋한 비밀 — base..HEAD diff의 추가 라인에서 검출
        let repo = git_repo("leak");
        let state = sg_state(Some("src/**"));
        let pre_head = verdict::resolve_git_head(&repo);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join("src/leak.rs"),
            "token = \"ghp_0123456789abcdefghijklmnopqrstuvwxyz\"\n",
        )
        .unwrap();
        git_run(&repo, &["add", "src/leak.rs"]);
        git_run(&repo, &["commit", "-q", "-m", "leak"]);
        let err =
            enforce_scope_gate_and_commit(&repo, &repo, &state, pre_head.as_deref()).unwrap_err();
        assert!(
            err.contains("pattern=github_pat"),
            "커밋된 비밀 검출: {err}"
        );
        assert!(!err.contains("ghp_0123456789"), "비밀 바이트 미출력: {err}");
        std::fs::remove_dir_all(&repo).ok();

        // (b) 미트래킹 파일 본문의 개인 홈 경로 — diff에 없어도 본문 스캔으로 검출
        let repo2 = git_repo("leak2");
        std::fs::create_dir_all(repo2.join("src")).unwrap();
        std::fs::write(
            repo2.join("src/notes.txt"),
            "see /Users/alice/secret/plan.md\n",
        )
        .unwrap();
        let pre2 = verdict::resolve_git_head(&repo2);
        let err2 = enforce_scope_gate_and_commit(
            &repo2,
            &repo2,
            &sg_state(Some("src/**")),
            pre2.as_deref(),
        )
        .unwrap_err();
        assert!(
            err2.contains("pattern=personal_home_path"),
            "미트래킹 누출 검출: {err2}"
        );
        assert!(!err2.contains("/Users/alice"), "개인 경로 미출력: {err2}");
        std::fs::remove_dir_all(&repo2).ok();

        // (c) 상한 초과 — 스코프는 통과인 6 파일
        let repo3 = git_repo("cap");
        std::fs::create_dir_all(repo3.join("src")).unwrap();
        for i in 0..6 {
            std::fs::write(repo3.join(format!("src/m{i}.rs")), "fn m() {}\n").unwrap();
        }
        let pre3 = verdict::resolve_git_head(&repo3);
        let err3 = enforce_scope_gate_and_commit(
            &repo3,
            &repo3,
            &sg_state(Some("src/**")),
            pre3.as_deref(),
        )
        .unwrap_err();
        assert!(err3.contains("too_many_changed_files"), "상한 차단: {err3}");
        std::fs::remove_dir_all(&repo3).ok();
    }

    #[test]
    fn enforce_scope_gate_fails_closed_on_git_inspection_failure() {
        // (a) git 저장소가 아닌 디렉터리 — 첫 검사(git rev-parse HEAD)부터 fail-closed Err
        //     (스폰은 성공하지만 git이 exit 128로 실패하는 경우)
        let dir = std::env::temp_dir().join(format!("dg-sg-nogit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let err = enforce_scope_gate_and_commit(&dir, &dir, &sg_state(None), None).unwrap_err();
        assert!(
            err.starts_with("[Guard] scope_gate git inspection failed"),
            "{err}"
        );
        assert!(err.contains("git rev-parse HEAD"), "{err}");
        assert!(err.contains("\nFix: "), "2행 가드: {err}");

        // (b) 유효 저장소 + 존재하지 않는(잃어버린) pre_head — base..HEAD diff 검사가
        //     실패해도 절대 빈 베터로 흡수되지 않고 fail-closed Err(P1-3 핵심:
        //     커밋된 변경분이 0건으로 위장되어 게이트를 우회하는 일이 없다)
        let repo = git_repo("failclosed");
        let before = verdict::resolve_git_head(&repo);
        let err2 = enforce_scope_gate_and_commit(
            &repo,
            &repo,
            &sg_state(Some("src/**")),
            Some("deadbeefdeadbeefdeadbeefdeadbeefdeadbeef"),
        )
        .unwrap_err();
        assert!(
            err2.starts_with("[Guard] scope_gate git inspection failed"),
            "{err2}"
        );
        assert!(err2.contains("git diff --name-only"), "{err2}");
        assert!(err2.contains("\nFix: "), "2행 가드: {err2}");
        // 실패 시 git add/commit 0회 — HEAD·스테이징 불변
        assert_eq!(verdict::resolve_git_head(&repo), before, "커밋 없음");
        let st = git_output(&repo, &["status", "--porcelain"]).unwrap();
        assert!(st.trim().is_empty(), "차단 시 스테이징 없음: {st}");
        std::fs::remove_dir_all(&dir).ok();
        std::fs::remove_dir_all(&repo).ok();
    }

    #[test]
    fn porcelain_and_diff_parsers_handle_renames_and_nulls() {
        // -z 포맷: 리네임은 `R  new\0old\0`(실측 계약) — 양쪽 경로 수집.
        // XY는 2자 고정(미지정 칸은 공백) — 원본쪽은 삭제(D )로 펼친다.
        let entries = parse_porcelain_entries_z("R  b.txt\0a.txt\0?? c.txt\0D  d.txt\0");
        assert_eq!(
            entries,
            vec![
                ("D".to_string(), "a.txt".to_string()),
                ("R ".to_string(), "b.txt".to_string()),
                ("??".to_string(), "c.txt".to_string()),
                ("D ".to_string(), "d.txt".to_string()),
            ]
        );
        // 빈 트레일링 NUL·짧은 엔트리 무시
        assert!(parse_porcelain_entries_z("\0").is_empty());
        assert!(parse_porcelain_entries_z("ab\0").is_empty());
        // diff 파서 — +++ 헤더 파일 추적·+++ 라인 제외·커밋된 헤더 재설정
        let diff = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1 +1,2 @@\nold\n+let secret = 1;\ndiff --git a/b.txt b/b.txt\n--- /dev/null\n+++ b/b.txt\n@@ -0,0 +1 @@\n+added\n";
        let lines = parse_added_diff_lines(diff);
        assert_eq!(
            lines,
            vec![
                ("src/a.rs".to_string(), "let secret = 1;".to_string()),
                ("b.txt".to_string(), "added".to_string()),
            ]
        );
    }

    #[test]
    fn verifier_and_advisor_argv_respect_roster_cli_and_clean_room() {
        let dir = std::env::temp_dir().join(format!("dg-roster-cli-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let herdr = dir.join(".herdr");
        std::fs::create_dir_all(&herdr).unwrap();
        std::fs::write(
            herdr.join("roster.json"),
            r#"{"profiles":{"quota-saver":{"roles":{
                "verifier":{"cli":"claude","model":"v-model","readonly":true},
                "advisor":{"cli":"codex","model":"a-model","readonly":true}}}}}"#,
        )
        .unwrap();
        let cfg = ExecConfig {
            hc_bin: "hc".to_string(),
            dg_bin: "dg".to_string(),
            repo_dir: dir.clone(),
        };
        let state = init_state("fk_cli", 2);
        // verifier — claude argv + 클린룸(--setting-sources user), 프롬프트는 -p 뒤 마지막
        let vp = PathBuf::from(".herdr/verify/fk_cli-verdict.json");
        let argv = verifier_inner_argv(&cfg, &state, &vp);
        let bin = argv[0]
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(&argv[0])
            .to_string();
        assert_eq!(bin, "claude", "로스터 verifier cli 존중: {argv:?}");
        assert!(argv.iter().any(|a| a == "--setting-sources"), "{argv:?}");
        let sp = argv.iter().position(|a| a == "--setting-sources").unwrap();
        assert_eq!(argv[sp + 1], "user");
        let p = argv.iter().position(|a| a == "-p").unwrap();
        assert_eq!(argv.len(), p + 2, "프롬프트가 -p 뒤 마지막 원소: {argv:?}");
        assert!(
            argv[p + 1].contains("검증하라"),
            "검증 프롬프트: {}",
            argv[p + 1]
        );
        // advisor — codex argv + 클린룸(read-only·문서 0바이트·사용자 설정 무시)
        let aargv = advisor_inner_argv(&cfg, &state);
        assert!(argv_uses_codex(&aargv), "codex 감지: {aargv:?}");
        assert!(aargv
            .windows(2)
            .any(|w| w[0] == "-s" && w[1] == "read-only"));
        assert!(aargv
            .windows(2)
            .any(|w| w[0] == "-c" && w[1] == "project_doc_max_bytes=0"));
        assert!(aargv.iter().any(|a| a == "--ignore-user-config"));
        // 프롬프트는 마지막 위치 인자(클린룸 플래그는 그 앞) — G3 자문 프롬프트 검증
        let last = aargv.last().unwrap();
        assert!(last.contains("G3 자문"), "프롬프트가 마지막: {last}");
        let before_last = &aargv[..aargv.len() - 1];
        assert!(before_last
            .windows(2)
            .any(|w| w[0] == "-s" && w[1] == "read-only"));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn issue_merge_seal_writes_verifiable_seal() {
        let repo = git_repo("seal");
        let cfg = ExecConfig {
            hc_bin: "hc".to_string(),
            dg_bin: "dg".to_string(),
            repo_dir: repo.clone(),
        };
        let mut state = init_state("fk_seal", 2);
        state.fork_id = "fk_seal".to_string();
        // verdict 파일 — verdict_sha256 계산 대상
        std::fs::create_dir_all(repo.join(".herdr/verify")).unwrap();
        std::fs::write(
            repo.join(".herdr/verify/fk_seal-verdict.json"),
            "{\"decision\":\"pass\"}",
        )
        .unwrap();
        state.last_verdict_path = Some(".herdr/verify/fk_seal-verdict.json".to_string());
        let executor = RealPipelineExecutor::new(cfg);
        let path = executor.issue_merge_seal(&state, &repo, 42).unwrap();
        assert!(
            path.to_string_lossy().contains("advisor-pass-fk"),
            "{}",
            path.display()
        );
        let raw = std::fs::read_to_string(&path).unwrap();
        let seal: dgate_core::hook::MergeSeal = serde_json::from_str(&raw).unwrap();
        assert_eq!(seal.schema_version, 2);
        assert_eq!(seal.kind, "dgate-merge-seal");
        assert_eq!(seal.decision, "pass");
        assert_eq!(seal.pr_number, Some(42));
        assert_eq!(seal.fork_id, "fk_seal");
        let head = verdict::resolve_git_head(&repo).unwrap();
        assert_eq!(seal.head_sha, head, "발급 시점 HEAD 결속");
        assert_eq!(
            seal.verdict_sha256,
            Some(dgate_core::hook::sha256_hex(b"{\"decision\":\"pass\"}")),
            "verdict 파일 지문"
        );
        // 발급된 봉인으로 머지 게이트 검증 통과·PR 번호 결속
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        let cwd = repo.to_str().unwrap();
        assert!(dgate_core::hook::verify_merge_seal_for_command(
            Some(cwd),
            "gh pr merge 42 --squash",
            now
        )
        .is_ok());
        assert!(dgate_core::hook::verify_merge_seal_for_command(
            Some(cwd),
            "gh pr merge 43 --squash",
            now
        )
        .is_err());
        std::fs::remove_dir_all(&repo).ok();
    }

    // ---------- HARNESS-D2a: EvidenceBundle 결합·서명 정규화·프롬프트 계약 ----------

    fn d2a_bundle() -> EvidenceBundleRef {
        EvidenceBundleRef {
            path: ".herdr/verify/evidence-bundle-fk_d2a.json".to_string(),
            sha256: "a".repeat(64),
            head_sha: "abc1234def".to_string(),
            diff_fingerprint: "d".repeat(64),
        }
    }

    fn pass_validation(bundle: Option<EvidenceBundleRef>) -> VerdictValidationResult {
        VerdictValidationResult {
            valid: true,
            effective_decision: VerdictDecision::Pass,
            errors: Vec::new(),
            document: Some(dgate_core::verdict::VerdictDocument {
                schema_version: 1,
                fork_id: "fk_d2a".to_string(),
                target_head: Some("abc1234def".to_string()),
                decision: "pass".to_string(),
                reason: "pass".to_string(),
                action_required: None,
                findings: Vec::new(),
                checked_commands: None,
                artifacts: None,
                merge_danger: None,
                producer_model: None,
                evidence_bundle_ref: bundle,
                failure_class: None,
            }),
        }
    }

    #[test]
    fn verdict_bundle_coupling_requires_exact_sha256_match() {
        let bundle = d2a_bundle();
        let mut state = init_state("fk_d2a", 2);
        state.last_evidence_bundle = Some(bundle.clone());
        let (decision, errors) =
            enforce_verdict_bundle_coupling(&pass_validation(Some(bundle.clone())), &state);
        assert_eq!(decision, VerdictDecision::Pass);
        assert!(errors.is_empty(), "{errors:?}");

        let mut tampered = bundle;
        tampered.sha256.replace_range(0..1, "b");
        let (decision, errors) =
            enforce_verdict_bundle_coupling(&pass_validation(Some(tampered)), &state);
        assert_eq!(
            decision,
            VerdictDecision::Human,
            "sha256 한 글자 차이도 fail-closed"
        );
        assert!(
            errors.iter().any(|e| e.contains("exact match")),
            "{errors:?}"
        );

        let (decision, errors) = enforce_verdict_bundle_coupling(&pass_validation(None), &state);
        assert_eq!(
            decision,
            VerdictDecision::Human,
            "번들 참조 누락 pass는 fail-closed"
        );
        assert!(
            errors.iter().any(|e| e.contains("exact match")),
            "{errors:?}"
        );
    }

    #[test]
    fn failure_signature_strips_sha_like_tokens_without_collapsing_distinct_causes() {
        let stripped =
            strip_sha_like_tokens("cache failed at abc1234deadbeef, then deadbee but keep abc123");
        assert!(!stripped.contains("abc1234deadbeef"), "{stripped}");
        assert!(!stripped.contains("deadbee"), "{stripped}");
        assert!(
            stripped.contains("abc123"),
            "6자 hex는 SHA-like 상한 밖이므로 유지: {stripped}"
        );

        let sig_a = canonical_signature_for(
            VerificationFailureClass::TestFail,
            "verifier",
            "cache failed abc1234deadbeef",
        );
        let sig_b = canonical_signature_for(
            VerificationFailureClass::TestFail,
            "verifier",
            "cache failed 9999999aaaaaaa",
        );
        assert_eq!(sig_a, sig_b, "SHA-like 토큰만 다르면 같은 원인 서명");
        let sig_c = canonical_signature_for(
            VerificationFailureClass::TestFail,
            "verifier",
            "different failure abc1234deadbeef",
        );
        assert_ne!(sig_a, sig_c, "원인이 다르면 서명도 달라야 함");
    }

    #[test]
    fn coder_and_verifier_prompts_carry_redesign_and_evidence_bundle_contracts() {
        let bundle = d2a_bundle();
        let mut state = init_state("fk_d2a", 2);
        state.last_evidence_bundle = Some(bundle.clone());
        let coder = coder_prompt(
            &state,
            2,
            Some(
                "hypothesis redesign: root
rejected: old
new approach: new
files: src/a.rs",
            ),
            None,
        );
        assert!(
            coder.contains("rejected approach를 반복하지 말고"),
            "{coder}"
        );
        assert!(coder.contains(&bundle.sha256), "{coder}");
        assert!(
            coder.contains("무관한 파일로 변경을 확대하지 마라"),
            "{coder}"
        );

        let verifier = verifier_prompt(&state, Path::new(".herdr/verify/fk_d2a-verdict.json"));
        assert!(verifier.contains(&bundle.path), "{verifier}");
        assert!(verifier.contains(&bundle.sha256), "{verifier}");
        assert!(verifier.contains("evidence_bundle_ref"), "{verifier}");
        assert!(verifier.contains("정확히 복사하라"), "{verifier}");
    }

    #[test]
    fn fast_gate_without_configuration_is_honestly_skipped_not_fake_passed() {
        let repo = std::env::temp_dir().join(format!("dg-fastgate-empty-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(&repo).unwrap();
        let cfg = ExecConfig {
            hc_bin: "hc".to_string(),
            dg_bin: "dg".to_string(),
            repo_dir: repo.clone(),
        };
        let state = init_state("fk_d2a", 2);
        let (status, bundle, summary, class, sig) = execute_fast_gate(&cfg, &state, None);
        assert_eq!(status, FastGateStatus::SkippedNotConfigured);
        assert_eq!(bundle, None);
        assert_eq!(summary, None);
        assert_eq!(class, None);
        assert_eq!(sig, None);
        std::fs::remove_dir_all(&repo).ok();
    }

    #[test]
    fn real_executor_exposes_pre_coder_head_for_crash_recovery() {
        let repo = git_repo("prehead");
        let cfg = ExecConfig {
            hc_bin: "hc".to_string(),
            dg_bin: "dg".to_string(),
            repo_dir: repo.clone(),
        };
        let executor = RealPipelineExecutor::new(cfg);
        let mut state = init_state("fk_pre", 2);
        state.worktree_path = Some(repo.display().to_string());
        let expected = verdict::resolve_git_head(&repo).unwrap();
        assert_eq!(
            executor.pre_coder_head(&state).as_deref(),
            Some(expected.as_str())
        );
        std::fs::remove_dir_all(&repo).ok();
    }
}
