//! dgate-cli — 결정 게이트 네이티브 CLI(v2 Rust).
//!
//! `src/decision/dg.ts`(TS v1)의 15명령 + `hook`·`setup`·`dispatch`를 완전 패리티로
//! 제공한다. 같은 플래그·JSON 스키마 키·종료 코드·안전 폴백을 유지하며,
//! `crates/dgate-core`의 모든 판정 로직을 그대로 호출한다(판정 중복 구현 없음).
//!
//! 외부 연결:
//! - `src/bin/dg.rs`·`src/bin/dgate.rs`가 이 lib의 `run()`을 호출한다(듀얼 bin 경고 해소).
//! - Node v1(`src/decision/dg.ts`)과 동일 SQLite SSOT를 공유한다(양방향 호환).
//!
//! 주의:
//! - 안전 폴백(§3.5): DB 오류 시 stderr 경고 + 안전 JSON + exit 0(게이트 SPOF 차단).
//!   단, 잘못된 enum·플래그 등 입력 검증 오류는 exit 2, verdict fail-closed는 3,
//!   worktree remove 게이트 거부는 4다.
//! - 모든 쓰기/조회 진입점은 트랜잭션 내 `settle_orphans`를 먼저 실행한다(§4.6).
//!   `stats`·`report`는 읽기전용 연결만 쓰며 절대 호출하지 않는다.

pub mod args;
pub mod commands;
pub mod util;

use args::ParsedArgs;
use util::{eprint_line, CmdResult, DgError};

/// 인식 가능한 명령 15종 + v2 신규 명령.
pub const COMMANDS: [&str; 30] = [
    "route", "gate", "close", "touch", "record", "backprop", "attempt", "retro",
    "reconcile", "settle-orphans", "wrap", "compact", "stats", "checkpoint", "worktree", "report",
    "hook", "setup", "dispatch", "dispatch-mode", "explore", "send", "reap", "suggest-sublead",
    "suggest-session", "pipeline", "merge-train", "serve", "footprint", "todo-location",
];

const HELP: &str = "dg — decision gate CLI (plan-r2.1 §4.7, v2 native Rust)

사용법:
  dg route --task-kind <explore_read|code_search|static_check|single_edit|multi_edit|test_or_deploy|swarm_fanout> [--project <dir>] [--title <text>] [--context <text>] [--decision-api <off|shadow|on>] [--api-eval] [--require-worktree] [--json]
  dg gate --route <r> --tool-class <c> [--fork <id>] [--risk <low|medium|high>] [--conversation <id>] [--project <dir>] [--context <text>] [--decision-api <off|shadow|on>] [--api-eval] [--json]
  dg close --fork <id> --outcome <ok|fail|rerouted> [--ok 0|1] [--by dispatcher|lead|worker|ttl|verifier] [--reason <text>] [--json]
  dg touch --fork <id> [--ttl-ms <n>] [--json]
  dg record --route <r> --tool-class <c> --tool <name> --ok <0|1> [--weight 1.0] [--is-retry] [--conversation <id>] [--source <hook|agy_stream|transcript|rest_api|cli|wrap|ttl_orphan|neon_backprop>] [--target-hash <h>] [--error <snippet>] [--step <n>] [--command <text>] [--dedupe <key>] [--fork <id>] [--input-tokens <n>] [--output-tokens <n>] [--cache-read-tokens <n>] [--cache-write-tokens <n>] [--cost-usd <usd>] [--cost-status reported|estimated] [--project <dir>] [--json]
  dg backprop --fork <id> [--penalty 2.0] [--reason <text>] [--json]
  dg backprop --fork <id> --verdict-file <p> [--expected-head <sha>] [--max-reworks 2] [--json]
  dg attempt --fork <id> [--bump-gen] [--json]
  dg retro --fork <id> [--out <path>] [--json]
  dg reconcile [--db <path>] [--json]                      # hc finished 터미널 ↔ 열린 fork 대조, exit 코드로 닫기
  dg settle-orphans [--no-hc] [--json]                    # reconcile 뒤 TTL 초과분 abandoned 정산
  dg todo-location [show | clear | <위치규칙>] [--repo <dir>] [--json]   (프로젝트 TODO 위치를 <repo>/.herdr/todo-path에 등록 — 웹 할 일 패널이 바로 읽음)
  dg wrap --route <r> --tool-class <c> [--fork <id>] [--role <r>] [--label <l>] [--parent-fork <id>] [--source wrap] [--require-artifact <path>] [--require-nonempty] [--require-stdout-nonempty] [--stall-ms 300000] [--stall-action kill|warn] [--max-ms 1200000] [--heartbeat-ms 60000] [--kill-grace-ms 1000] [--expected-gen <n>] [--expected-attempt <n>] [--sanitize-env] [--allow-env K1,K2] [--usage-source auto|pi|devin|agy|claude|codex|none] [--retry 1] [--retry-causes transient_network,no_result] [--json] -- <cmd…>
  dg compact [--max-events 50000] [--days 30] [--json]
  dg stats [--cost] [--timing] [--savings] [--sublead-wake-tokens <n>] [--project <dir>] [--fork <id>] [--days 14] [--db <path>] [--json]
  dg checkpoint create --worktree <path> --run-id <id> [--repo <dir>] [--name <wtName>] [--checkpoint-root <dir>] [--json]
  dg checkpoint verify --dir <checkpointDir> [--json]
  dg checkpoint restore --dir <checkpointDir> --target <worktreeDir> [--json]
  dg worktree remove --worktree <path> [--repo <dir>] [--run-id <id>] [--name <wtName>] [--checkpoint-root <dir>] [--force] [--json]
  dg report [--days 14] [--project <dir>] [--out <path>] [--repo <dir>] [--db <path>] [--json]
  dg hook --guard | --collect        (stdin JSON → guard deny/allow | collect {})
  dg setup [--check] [--json] [--yes] [--force] [--repo <dir>]
  dg dispatch --task-kind <k> [--risk low|medium|high] [--repo <dir>] [--roster <path>] [--db <path>] [--run-id <id>] [--task-file <path>] [--idx <n>] [--active-explore <n>] [--active-coding <n>] [--dry-run] [--context <text>] [--decision-api <off|shadow|on>] [--api-eval] [--json]
  dg dispatch-mode [--set off|strict]   (strict: delegate_swarm wrap은 dispatch 발급 --fork만 허용)
  dg explore <조사 범위> [--repo <dir>] [--label <slug>] [--bg] [--out <file>] [--cli <pi|devin|agy|claude|codex>] [--model <m>] [--stall-ms 180000] [--max-ms 600000] [--dry-run] [--json]   (저비용 읽기전용 explore 워커 1줄 위임 — HERDR_READONLY=1 + dg wrap 자동 감싸기, --bg는 hc run 병렬 기동)
  dg send <addr> <message…> [--attempts N]   (hc send + 전달 확인·재전송, 미확인 exit 1)
  dg reap [--minutes 30] [--role <role>] [--owner <addr>] [--dry-run]   (종료 터미널 유휴 창 경과 후 자동 정리)
  dg suggest-sublead [--project <dir>] [--db <path>] [--active-workers <n>] [--max-subleads <2..4>] [--scopes <p1,p2,...>] [--json]   (3축 DB 신호 기반 sublead 분리 제안; --scopes 지정 시 DB 없이 사전 분해 판정)
  dg suggest-session [--role coder|verifier|advisor] [--door one-way|two-way] [--files <n>] [--same-domain] [--queued <n>] [--session-tasks <n>] [--session-turns <n>] [--compacted] [--consecutive-errors <n>] [--project <dir>] [--db <path>] [--json]   (하이브리드 세션 수명 정책 판정: ephemeral vs warm_reuse + 리셋 판정, LLM 0호출)
  dg pipeline init --fork <id> --brief <path> --branch <name> [--worktree <dir>] [--scope <glob>] [--max-reworks 2] [--coder-model <m>] [--verifier-model <m>] [--state-dir <dir>] [--json]   (결정적 파이프라인 상태 파일 생성)
  dg pipeline step --fork <id> --event <coder-ok|coder-fail|verdict|g3-pass|g3-fail> [--head <sha>] [--verdict-file <path>] [--pr <num>] [--reason <text>] [--stalled] [--state-dir <dir>] [--json]   (상태 전이 → 다음 결정적 액션; 에스컬레이션 exit 3)
  dg pipeline status --fork <id> [--state-dir <dir>] [--json]   (위상·시도·전이 이력 조회, 읽기 전용)
  dg pipeline run --fork <id> [--state-dir <dir>] [--repo <dir>] [--max-steps 20] [--dry-run] [--json]   (0토큰 자동 구동 — hc+dg wrap 워커 스폰 루프; ReadyPr exit 0, 에스컬레이션 exit 3)
  dg merge-train --pr <num> [--repo <dir>] [--ci-label ci-full] [--max-reruns 1] [--worktree <path>] [--poll-interval-ms 5000] [--timeout-ms 1800000] [--dry-run] [--json]   (직렬 머지 트레인: update-branch → ci-full → 재시도 → squash merge; sublead 금지)
  dg footprint scan [--roots a,b] [--since-min 60] [--no-workers] [--json]   (파일시스템 발자국 + 워커 범위 감사 → ~/.local/state/dgate/footprint/latest.json)
  dg footprint show [--since 2h] [--json]   (최근 스냅숏·히스토리 창)
  dg serve [--port 4747] [--repo <dir>] [--db <path>] [--poll-ms 1500] [--scope-tabs 4] [--public-origin <url,...>] [--cf-access-team <team>] [--cf-access-aud <aud,...>] [--cf-access-email <email,...>] [--auto-wake] [--auto-wake-idle-secs 60] [--auto-wake-solo-secs 180] [--auto-wake-cooldown-secs 300] [--auto-wake-max 3] [--auto-wake-state <path>]   (실시간 OS 프로세스 ps/hc/herdr + Decision Gate SSE 웹 대시보드, 127.0.0.1 전용; 외부 공개 시 Cloudflare Access JWT 이중 검증 및 잔여 TODO 유휴·단독 리드 자율 깨우기 지원·토글 영속화)

라우트 r: file_select|tool_select|retry_or_abort|delegate_swarm
공용: --db <path>는 DGATE_DB_PATH·DECISION_ORCHESTRATOR_DB_PATH·GEMINI_TRICK_DB_PATH보다 우선. --roster <path>/--profile <name> 명시 시
route·gate에 roster 기반 동적 θ_sharp 적용 (미지정 시 0.70).
Decision API: DECISION_API=off|shadow|on + GEMINI_DECISION_API_KEY (기본 gemini-decision-2, 실패 시 TYPESAFE_API_KEY/JEV_API_KEY로 jev-latest 자동 폴백; 모두 부재 시 off 강등).
--decision-api는 env를 덮어쓰고, --context/--api-eval은 measured 기반에서도 평가를 강제한다.
DB 경로: DGATE_DB_PATH 환경변수(레거시 별칭 DECISION_ORCHESTRATOR_DB_PATH·GEMINI_TRICK_DB_PATH) 또는 기본 ~/.local/state/dgate/decision.db";

/// CLI 진입점 — 인자 파싱·명령 라우팅·폴백 처리 후 exit code를 반환한다.
pub fn run<I, S>(argv: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let argv: Vec<String> = argv.into_iter().map(Into::into).collect();
    if argv.is_empty() || argv[0] == "--help" || argv[0] == "-h" {
        println!("{HELP}");
        return if argv.is_empty() { 2 } else { 0 };
    }
    let cmd = argv[0].clone();
    if !COMMANDS.contains(&cmd.as_str()) {
        eprint_line(&format!("unknown command: {cmd}\n\n{HELP}"));
        return 2;
    }
    // 스테일 바이너리 경고 — pull/커밋 후 미빌드 감지(stderr 1줄, 판정 불가 시 조용)
    util::warn_if_stale_binary();
    // checkpoint/worktree/pipeline은 2단 서브커맨드 — 동사를 먼저 떼고 나머지를 플래그로 파싱.
    // send는 위치 인자(주소 + 메시지)를 플래그로 정규화한다.
    let (sub, flag_args): (Option<String>, Vec<String>) = if cmd == "checkpoint"
        || cmd == "worktree"
        || cmd == "pipeline"
        || cmd == "footprint"
    {
        match argv.get(1) {
            Some(s) => (Some(s.clone()), argv[2..].to_vec()),
            None => (None, argv[1..].to_vec()),
        }
    } else if cmd == "send" {
        let to = argv.get(1).cloned().unwrap_or_default();
        let message = if argv.len() > 2 { argv[2..].join(" ") } else { String::new() };
        (
            None,
            vec!["--to".to_string(), to, "--message".to_string(), message],
        )
    } else if cmd == "explore" {
        (None, commands::explore::normalize_explore_argv(&argv[1..]))
    } else {
        (None, argv[1..].to_vec())
    };

    let parsed: ParsedArgs = match args::parse_args(&flag_args) {
        Ok(p) => p,
        Err(e) => {
            eprint_line(&format!("[dg] {e}"));
            return 2;
        }
    };
    let json = args::bool_flag(&parsed, "json");

    let result: CmdResult = match cmd.as_str() {
        "route" => commands::route::cmd_route(&parsed, json),
        "gate" => commands::gate::cmd_gate(&parsed, json),
        "close" => commands::close::cmd_close(&parsed, json),
        "touch" => commands::touch::cmd_touch(&parsed, json),
        "record" => commands::record::cmd_record(&parsed, json),
        "backprop" => commands::backprop::cmd_backprop(&parsed, json),
        "attempt" => commands::attempt::cmd_attempt(&parsed, json),
        "retro" => commands::retro::cmd_retro(&parsed, json),
        "reconcile" => commands::settle_orphans::cmd_reconcile(&parsed, json),
        "settle-orphans" => commands::settle_orphans::cmd_settle_orphans(&parsed, json),
        "wrap" => commands::wrap::cmd_wrap(&parsed, json),
        "compact" => commands::compact::cmd_compact(&parsed, json),
        "stats" => commands::stats::cmd_stats(&parsed, json),
        "checkpoint" => commands::checkpoint::cmd_checkpoint(sub.as_deref(), &parsed, json),
        "worktree" => commands::worktree::cmd_worktree(sub.as_deref(), &parsed, json),
        "report" => commands::report::cmd_report(&parsed, json),
        "hook" => commands::hook::cmd_hook(&parsed, json),
        "setup" => commands::setup::cmd_setup(&parsed, json),
        "dispatch" => commands::dispatch::cmd_dispatch(&parsed, json),
        "dispatch-mode" => commands::dispatch_mode::cmd_dispatch_mode(&parsed, json),
        "explore" => commands::explore::cmd_explore(&parsed, json),
        "send" => commands::send::cmd_send(&parsed, json),
        "reap" => commands::reap::cmd_reap(&parsed, json),
        "todo-location" => commands::todo_location::cmd_todo_location(&parsed, json),
        "suggest-sublead" => commands::suggest_sublead::cmd_suggest_sublead(&parsed, json),
        "suggest-session" => commands::suggest_session::cmd_suggest_session(&parsed, json),
        "pipeline" => commands::pipeline::cmd_pipeline(sub.as_deref(), &parsed, json),
        "merge-train" => commands::merge_train::cmd_merge_train(&parsed, json),
        "serve" => commands::serve::cmd_serve(&parsed, json),
        "footprint" => commands::footprint::cmd_footprint(sub.as_deref(), &parsed, json),
        _ => unreachable!("command list checked above"),
    };

    match result {
        Ok(code) => code,
        Err(DgError::Usage(e)) => {
            eprint_line(&format!("[dg] {e}"));
            2
        }
        Err(DgError::Fatal(msg)) => {
            if cmd == "wrap" {
                // wrap은 자체 DB 폴백을 이미 수행한다 — 남은 Fatal은 진짜 내부 오류
                eprint_line(&format!("[dg wrap] fatal: {msg}"));
                return 1;
            }
            // 안전 폴백(§3.5): stderr 경고 + 안전 JSON + exit 0
            eprint_line(&format!("[dg] db fallback: {msg}"));
            let fb = util::fallback_json(&cmd, &msg, &parsed);
            println!("{fb}");
            0
        }
    }
}
