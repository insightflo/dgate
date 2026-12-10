# `Tencent/LoopForge` 실측 분석 — 우리 `decision-orchestrator` 도입 후보

> **Status: Historical Analysis (Pre-v2)** — `decision-orchestrator` and `src/decision/*.ts` references reflect the retired Node v1 architecture now superseded by `dgate` (`crates/dgate-core`, `crates/dgate-cli`). Start at the [Docs Hub](./README.md).

- 작성: `w-pi-ds-loopforge` (지시서 `.verify/brief-loopforge.md`)
- 조사 시각: 2026-11-19 (KST)
- 조사 방법: 원격 저장소 `git clone --depth 1` 후 정적 코드·문서 읽기(실행·빌드·도커 기동은 하지 않음)
- 산출물 범위: 이 파일 1개 (+ ICM 메모리 1건, 저장소 소스는 무수정)

---

## 0. 결론 요약

1. **정체**: LoopForge는 `Tencent`가 MIT로 공개한 **셀프호스팅 "에이전트 개발 플랫폼"**이다. Go 293,502줄(테스트·웹 포함, `web/` 제외 집계), `internal/` 1,359개 Go 파일, MySQL + Docker 샌드박스 + 웹 UI + 원격 러너 + SOP 워크플로 엔진으로 구성된다. 즉 우리 `herdr+hc` 오케스트레이터의 **대체 라이브러리가 아니라 상위 제품**이다. 통째 이식은 비권장(§7).
2. **가장 중요한 발견**: 우리가 이미 구현한 **통계 라우팅(EWMA Beta 사후평균·계층적 shrinkage·2연속 오류 강제 split·Neon backprop)** 은 LoopForge에 **존재하지 않는다**(`ewma|posterior|shrinkage|thompson|bandit` grep 0건). LoopForge의 분기 결정은 전부 **사람이 그래프에 선언한 정책**(`onFailure`, `MaxAttempts`, `MaxReworks`, `RejectTo`)이다. 따라서 "그들의 라우팅을 가져온다"는 방향은 성립하지 않고, **우리 라우터가 그들보다 앞선 자산**이다.
3. **반대로 우리에게 없는 것**은 라우팅이 아니라 **실행 수명주기의 정직성**이다. LoopForge는 ①exit 0 ≠ 성공, ②실패 원인별 재시도 억제, ③중단 ≠ 실패, ④무출력 스톨 감지, ⑤시크릿 리댁션, ⑥검증 verdict 구조화를 코드로 강제한다. 우리 `dg` SSOT는 이 6개 지점에서 **오염된 표본을 학습**하거나 **행 걸린 워커를 방치**할 수 있다. → **P0 6건**(§5).
4. P0 6건은 모두 **의존성 0, 기존 `dg`/훅/디스패처 계약을 깨지 않는 범위**(DDL 변경 없이 `error_snippet`·`metadata_json`·CLI 플래그로 수용)로 이식 가능하다. 예상 난이도 S~M.
5. 중기(P1) 7건은 비용 계정·시간 분리·아티팩트 계약·워크스페이스 체크포인트 등 **계측/자원 계층**이다(§6). 플랫폼 기능(웹 UI·MySQL·MCP 서버·스케줄러·10개 CLI 실행기)은 **Skip**(§7).

---

## 1. 실측 근거

| 항목 | 값 | 확인 방법 |
| --- | --- | --- |
| 저장소 | `https://github.com/Tencent/LoopForge` | `gh api repos/Tencent/LoopForge` |
| HEAD 커밋 | `451d38c8016d5e6e225909d21cca8071baf10412` (2026-11-19 01:52 +0800, "docs: mark LoopForge Local as legacy (#1068)") | `git log -1` |
| 공개 통계 | stars 3,856 / forks 546 / size 80,133KB / language Go | `gh api` |
| 라이선스 | `LICENSE` 본문 = **MIT**(Tencent 프리앰블 + 서드파티 고지). GitHub API `license` 필드는 `NOASSERTION` | `head LICENSE`, `gh api .license.spdx_id` |
| 주 언어·모듈 | Go 1.26.11, 모듈명 `agentflow`(상류 호환 유지 목적) | `go.mod`, `docs/architecture.md` |
| 규모(코드) | Go **293,502줄**(`web/` 제외), `internal/` **1,359** 파일 | `find -name '*.go' \| xargs wc -l` |
| 규모(웹) | `web/` 88MB(임베드된 상류 웹 UI) | `du -sh web` |
| 마이그레이션 | `migrations/000~038` + `seed`(수동 적용 항목 존재) | `ls migrations` |
| 임시 클론 | `/tmp/loopforge-inspect-52514` → **분석 종료 후 삭제 확인함**(부록 B) | — |

> 우리 저장소(대조 기준): `src/`+`scripts/`+`tests/` **13,850줄** TS, 의존성 0(`npm install` 불필요), Node `node:sqlite` 단일 구현.

---

## 2. LoopForge 구조 지도 (실측)

`docs/architecture.md`의 디렉터리 표와 실제 파일이 일치한다(표본 확인).

| 디렉터리 | 실제 역할 | 우리에게 의미 |
| --- | --- | --- |
| `internal/engine` | SOP 그래프 실행·노드 수명주기·재시도/재작업·휴먼 게이트·샌드박스 수명·딜리버리 | **P0/P1 근거의 대부분** |
| `internal/runeval` | 런 종료 후 사실(facts) 추출·핑퐁/도구반복/오류 집계·권고 적용 | P0-6·P1-1 |
| `internal/domain` | 도메인 계약: `GateResult`, `VerificationGate`, `RunTiming`, `token_pricing`, `RunEval*` | P0-1/2/6, P1-2/3 |
| `internal/runtime` | 실행기 프로토콜·샌드박스·워크스페이스 잠금/체크포인트·툴체인 설치 | P1-5/6 |
| `internal/runner` | 원격 실행기(개인/풀 머신) | Skip |
| `internal/httpapi` / `web` | HTTP·MCP 핸들러, 임베드 웹 UI | Skip |
| `internal/repo` | MySQL 영속성(도메인별 리포지토리) | Skip(우리는 SQLite SSOT) |
| `internal/procwatch` | 장기 외부 명령 **스톨·타임아웃·tail·리댁션** 감시 | **P0-4/P0-5** |
| `internal/observability` | 훅 브리지·OTLP 내보내기 | Skip(훅은 우리가 이미 보유) |
| `internal/knowledge` | 내장 지식/규칙 검색 | Skip(의존성 큼) |
| `internal/managedcli` | CLI 설치/버전/업데이트 관리 | Skip |
| `internal/tracker`, `gitegress`, `gitwork` | GitHub/工蜂 이슈·PR·푸시·MR 검증 | Skip(우리는 `git worktree`+`hc`) |
| `internal/gatemcp`, `cmd/agentflow-gate-mcp` | 에이전트용 **구조화 게이트 결과 MCP** | P0-6 근거 |
| `internal/schedule`, `botinteraction`, `notification`, `preview`, `cronexpr` | 스케줄·봇·알림·프리뷰 빌드·크론 | Skip |

---

## 3. 우리 시스템 현황 (대조 기준, 실측)

| 자산 | 파일 | 실측 핵심 |
| --- | --- | --- |
| 통계 엔진 | `src/decision/engine.ts` (888줄) | `GAMMA=0.92`, `M0=6`, `N_MIN=5`, `LAMBDA_MAX=0.25`, `FORCED_SPLIT_ERRORS=2`, `TTL_EXPLORE_MS=600000`/`TTL_CODING_MS=3600000`, `settleOrphans()`(engine.ts:635-660) |
| SSOT 스키마 | `src/decision/db.ts` (234줄) | `forks(status, closed_by, ttl_ms, last_touch_ms, metadata_json)`, `decision_events(source, ok, weight, is_retry, target_hash, error_snippet)`, `session_cursor(session_consec_err)`. **원인(cause) 컬럼 없음** |
| CLI 계약 | `src/decision/dg.ts` (702줄) | 9종 명령 + `wrap`(dg.ts:484-545). **`ok = child.status === 0`** (dg.ts:529) |
| 훅 가드/수집 | `.agents/hooks/dg-hook.ts` (372줄) | guard=`HERDR_READONLY` **fail-closed**, collect=**fail-open**, `busy_timeout=250ms` |
| 디스패처 | `scripts/dispatch.ts` (484줄) | `sharp`(리드 0턴)/`split` 분기, `MAX_CONCURRENT_EXPLORE=4`/`MAX_CONCURRENT_CODING=2`, `--dry-run`(임시 `:memory:` DB) |
| 런처 | `scripts/herdr-quad-launch.ts` (819줄) | 프로필 `quota-saver`/`agy-quad`, `hc wait 180s ×3`, 무진행 시 `dg close --outcome fail` |
| 백엔드 러너 | `src/backend/agentRunner.ts` (721줄) | `agy` spawn + Gemini REST 폴백. **`setTimeout` 0건(타임아웃/스톨 감지 없음)**, REST 루프 `for (round = 0; round < 6; round++)`(agentRunner.ts:573) |
| 매퍼 | `src/backend/transcriptMapper.ts`, `agyStreamMapper.ts` | 단계 파싱·오류 판정(`Command exited with code`), `targetHashForArgs`, `commandLineOfArgs` |

---

## 4. 우리 vs LoopForge 1:1 비교

### 4.1 중복(우리 동등 이상 — 이식 불필요)

| 기능 | LoopForge | 우리 | 판정 |
| --- | --- | --- | --- |
| 훅 기반 도구 결과 수집 | `internal/observability/hooks.go`(훅 브리지 NDJSON) | `dg-hook.ts` `--collect` + `decision_events` | 동등. **우리는 fail-open/ fail-closed 분리·`busy_timeout`까지 명시** → 우리 우위 |
| 읽기전용/위임 차단 | Docker 샌드박스 격리(`internal/runtime/sandbox_docker.go`) + 자격증명 마스킹(`internal/domain/mcp_masking.go`) | `dg-hook --guard` deny 목록 + `HERDR_READONLY` fail-closed | 방식 상이·목적 동등 |
| 고아/중단 정리 | 런 `park/requeue`, 워크스페이스 회수 | `settle-orphans` + Fork TTL | **의미론은 우리가 열등**(§4.2, P0-3) |
| 동시성 상한 | `runtime.NewManagerWithLimit(..., workerConcurrency)` | `MAX_CONCURRENT_EXPLORE=4`/`CODING=2`, worktree 최대 2 | 동등(그들은 더 세밀: §6 P1-5) |
| 노드 실패 시 상류 되돌림 | `RejectTo` + `MaxReworks` | `dg gate --route retry_or_abort` + 강제 split | 동등(우리는 **확률 기반 자동**, 그들은 **선언 기반**) |
| 진행 관측 UI | 웹 런 상세(노드 상태·툴 트레이스) | TUI `--watch-db` 읽기전용 구독 | 동등(형태만 다름) |

### 4.2 결손 — 그들에게 있고 우리에게 없음 (도입 후보)

| # | 결손 | 그들 근거 | 우리 결손 증거 | 우선순위 |
| --- | --- | --- | --- | --- |
| a | **exit 0 ≠ 성공** — 종료코드가 아니라 "터미널 결과·필수 산출물"로 성공 판정 | `engine/observability.go:99-215`(missingResult), `engine/artifacts.go:18,24`(sha256 계약), `node_outcome.go:89-103`(max-turns면 재시도 금지) | `dg.ts:529` `ok = child.status === 0` — 보고서 없이 exit 0 하면 성공 표본으로 기록 | **P0-1** |
| b | **실패 원인 분류 + 억제** | `node_outcome.go:89-103`, `109-128`(`onFailure` = loop/reject/fail/human), `105-107`(rework verdict) | `decision_events`에 cause 컬럼 없음(db.ts:126-147). `ok` 0/1 이분법 | **P0-2** |
| c | **중단(interrupt) ≠ 실패** — requeue하고 실패로 집계하지 않음 | `node_outcome.go:251-264` `requeueInterruptedNode`; CHANGELOG:45s 하트비트·DB 시계 기준 lease | `engine.ts:649-659` — TTL 고아를 `ok=0, weight=1.0, source='ttl_orphan'`으로 **실패 학습** | **P0-3** |
| d | **무출력 스톨 감지(kill)** | `procwatch/procwatch.go:60-68,113-115,139,182-200`(`Stall`), `tailLines=20` | `agentRunner.ts` 전체 `setTimeout` 0건, `hc wait`는 180s×3 이후에야 정리(herdr-quad-launch 계약) | **P0-4** |
| e | **시크릿 리댁션** | CHANGELOG 0.4.0 항목: `_API_KEY`/`_TOKEN`/`_SECRET`/`_PASSWORD` 전면 마스킹; `procwatch.Redact` | `error_snippet`(≤300자)에 도구 출력 원문 저장, `appendLog`에 명령/오류 원문. API 키를 URL에 넣는 경로 존재(agentRunner.ts:486,531) | **P0-5** |
| f | **검증 verdict 구조화 + fail-closed** | `domain/run.go:172-184` `GateResult{decision∈pass,rework,fail,human, reason, actionRequired, findings[]}`, `engine/gate_submit.go`(gate-result 아티팩트), `gatemcp` | Neon 검증은 브리프 마크다운의 `[PASS]/[FAIL]` 자유 텍스트 파싱 → 서식 이탈 시 판정 불가 | **P0-6a** |
| g | **실패 시 "loop retro" 자기서술 아티팩트** | `engine/observability.go:99-215` `buildLoopRetro()` — 신호 카운트+문제+권고를 마크다운으로 남겨 다음 시도에 컨텍스트 제공 | 실패 시 `dg close`만 하고 **왜 실패했는지 구조화 기록 없음** | **P0-6b** |
| h | **재작업 예산 소진 → 실패가 아니라 사람 파킹** | `node_outcome.go:68-80`("返工预算耗尽，等待人工决策") | `dg close --outcome fail`로 종결(herdr-quad-launch 계약) | **P1-7** |
| i | 런 시간 분해(실행/대기/월클록) | `domain/run_timing.go` `ComputeRunTiming`(간격 합집합, 재시도 중복 제거) | 대기(`hc wait`)와 실행을 구분 계측하지 않음 | **P1-3** |
| j | 비용 계정(캐시 읽기/쓰기 분리, unknown≠0) | `domain/token_pricing.go`(모델표), `docs/token-pricing.md`, `run.go:186-197`(`CostStatus`) | `state.totalTokensUsed`만 UI 표시, DB·판정에 미반영 | **P1-2** |
| k | 아티팩트 핸드오프 계약 | `engine/artifacts.go` `materializeInputs`, `ArtifactContract{name,path,mediaType,required}` | 노드 간 전달이 브리프 파일 경로 관례에 의존 | **P1-4** |
| l | 세대/시도 펜싱 | `node_outcome.go:37-48` `shouldCommitNodeOutcome(run.Generation, attempt)` | `closeFork`는 이중 종료만 거부(engine.ts:696), **늦게 도착한 이전 시도**의 판정 반영은 미차단 | **P1-5** |
| m | 워크스페이스 체크포인트·복원 | `runtime/workspace_checkpoint.go`(12MB 상한, 자격증명·캐시 제외, "저장 못하면 삭제 권한 없음") | worktree 최대 2를 회수 없이 유지 | **P1-6** |
| n | 런 후 평가→규칙 후보 | `runeval/facts.go:18-113`(핑퐁·도구반복·오류상위), `runeval/apply.go`(권고 자동 적용) | LESSONS는 수동 기록 | **P1-1**(자동 적용은 **Skip**) |

### 4.3 그들에게 없고 우리에게 있는 것 (교차 확인)

`grep -rin "ewma|posterior|shrinkage|thompson|bandit"` → **0건**. 즉 LoopForge에는:
- 확률적 라우팅·사후평균·콜드스타트 shrinkage·급성 회귀 강제 분기·검증 실패 역귀속(backprop)이 **없다**.
- 그들의 분기 품질은 "SOP 설계자(사람)가 그래프를 잘 쓰는가"에 전적으로 의존한다. 우리는 표본이 쌓이면 자동으로 개선된다.

**결론: 라우팅 계층은 우리 것을 유지·발전시키고, 수명주기 계층만 흡수한다.**

---

## 5. P0 — 즉시 도입 (경량·고효율)

> 공통 원칙: **DDL 변경 없이** `error_snippet` 규약(`cause=<enum>`)·`metadata_json`·CLI 플래그로 수용. 우리 계획서(`.verify/plan-r2.1.md` §3.3)의 스키마 동결을 깨지 않는다.

### P0-1. `exit 0 ≠ 성공` — 산출물 계약으로만 성공 확정

- **LoopForge 근거**: `engine/node_execute.go:1006-1030`(실패 후 루프 종료 조건), `engine/observability.go:159-163`("执行器退出 0，但 stream-json 没有 `type:result` / `agent.completed`（协议中断，不是门禁失败，也不要先当成 max-turns）"), `engine/artifacts.go:18`(`maxArtifactBytes`), `node_outcome.go:89-103`(`shouldRetryFailedAttempt`가 max-turns/verification 실패를 **재시도 대상에서 제외**).
- **우리 결손(실측)**: `src/decision/dg.ts:528-529` — `ok = child.status === 0`. `dg wrap ... -- pi ...`로 sharp 경로를 감싸므로, 워커가 보고서를 쓰지 않고 exit 0 하면 **성공 표본으로 EWMA에 반영**된다.
- **적용 지점**: `src/decision/dg.ts` `cmdWrap`(플래그 `--require-artifact <relpath>`·`--require-nonempty`), `scripts/dispatch.ts` `buildWorkerCommand`(sharp 경로에 브리프 경로 주입), `src/decision/engine.ts` `recordToolOutcome`(신규 cause 전달).
- **구현 스케치**:
  1. `cmdWrap` 종료 후 ①`exit===0` ②`--require-artifact` 파일 존재 ③크기>0 ④(선택)sha256 계산 중 **2개 이상 불충족 → `ok=0` + `error_snippet="cause=no_result"`**.
  2. 판정 등급: `cause=exit_nonzero | no_result | artifact_missing | gate_fail | max_turns`.
  3. `--require-artifact`는 **디스패처가 반드시 지정**(누락 시 `--dry-run` 실패).
- **기대 효과**: "성공으로 잘못 학습된 표본"이 사라져 p가 상향 거품을 일으키는 경로 차단. sharp 오분기 1회당 리드 턴(≈4~6턴) 절감.
- **난이도**: **S** (약 60~90줄 + 테스트 2건). 검증: `tests/decision-engine.test.ts`에 ①exit0+무산출물→ok0 ②exit0+산출물→ok1 ③exit1+산출물→ok0.

### P0-2. 실패 원인 분류 + 재시도 억제 + 실패 정책 enum

- **LoopForge 근거**: `node_outcome.go:109-117` `resolveGateOnFailure` → **`loop`/`reject`/`fail`/`human` 4값**(fallback `fail`); `node_outcome.go:50-90` 실패 경로 분기; `node_outcome.go:119-128` `isMaxTurnsErr`; `domain/agent.go:115-124` `AgentLoopPolicy{Enabled, MaxIterations, ExitCondition, OnExhausted, FeedbackPrompt}`.
- **우리 결손(실측)**: `src/decision/db.ts:126-147` — `decision_events`에 원인 컬럼 없음. `engine.ts` `recordToolOutcome`은 `ok` 0/1 + `error_snippet`만. 재시도 판단은 `is_retry`(engine.ts §4.5 규칙)로만 이뤄져 **"재시도해도 되는 실패인가"**를 보지 않는다.
- **적용 지점**: `src/decision/engine.ts`(`classifyFailure()` 신규 + `recordToolOutcome` 옵션 `cause`), `src/backend/transcriptMapper.ts`(오류 문자열 → cause 매핑: `max turns`/`without a terminal result`/`Command exited with code`/게이트 실패), `scripts/dispatch.ts`(재시도 스케줄 결정).
- **구현 스케치**:
  - `error_snippet` **접두 규약** `cause=maxturns;...` (길이 20자 예약) — DDL 무변경.
  - `RETRYABLE = { tool_error, transient_network }`, `NOT_RETRYABLE = { maxturns, verification, no_result, config }`.
  - 실패 정책은 태스크 종류별 기본값: `explore_read→human`, `single_edit→loop(1)`, `test_or_deploy→reject`, `swarm_fanout→fail`.
- **기대 효과**: max-turns·검증 실패를 재시도로 태우던 낭비 제거(계획 §2.2 시나리오 B의 "오류 2회 후 4~8턴 낭비" 항목 직접 타격). 통계 오염 감소.
- **난이도**: **S~M**(분류 함수 40줄 + 디스패처 분기 + 테스트).

### P0-3. 중단·고아를 "실패"로 학습하지 않기

- **LoopForge 근거**: `node_outcome.go:251-264` `requeueInterruptedNode`(인터럽트는 **실패가 아니라 재개 대기**); `node_outcome.go:210-249` `finishInterruptedAt`/`parkForResumeAt`; CHANGELOG 0.4.0 — "**a heartbeat's age is measured on the database clock** that stamped it, so skew ... neither reaps a live turn nor keeps a dead one".
- **우리 결손(실측)**: `src/decision/engine.ts:649-659` — TTL 초과 fork를 `status='abandoned'`, `decision_events(ok=0, weight=1.0, source='ttl_orphan')`으로 **정식 실패 표본** 처리. `last_touch_ms` 갱신 주체는 워커/디스패처의 `dg touch`(engine.ts:741)뿐이고, 장기 CLI 1회 실행 중에는 갱신되지 않는다.
- **정량 위험(실측 상수)**: `hc wait 180s × 3 = 540s` vs `TTL_EXPLORE_MS=600s` → **여유 60초**. `TTL_CODING_MS=3600s` 코딩 워커가 40분 이상 `touch` 없이 돌면 살아 있는 fork가 고아로 정산된다.
- **적용 지점**: `src/decision/engine.ts` `settleOrphans`, `recordToolOutcome`; `scripts/dispatch.ts`·`scripts/herdr-quad-launch.ts`(래퍼 루프에 `dg touch` 주기 삽입); `src/backend/agentRunner.ts`(장기 실행 중 touch 타이머).
- **구현 스케치**:
  1. **하트비트**: 워커 래퍼가 60초 간격 `dg touch --fork <id>`(실패 무시). `hc wait` 대기 루프에도 동일.
  2. **정산 시 EWMA 반영 정책**: `status='abandoned'` 유지하되 `ok=0, weight=**0.25**`(또는 실패 표본에서 제외) — 근거: 원인이 "품질"이 아니라 "관측 실패"이기 때문. `source='ttl_orphan'`으로 조회 시 분리 집계 가능.
  3. **(선택) DB 시계 기준**: `now`를 SQLite `strftime('%s','now')*1000`으로 읽어 프로세스 간 시계 차이 무력화.
- **기대 효과**: 장기 정상 작업이 p를 끌어내려 **불필요한 리드 승격**이 발생하는 편향 제거. 계획 §4.2의 shrinkage·prior 설계가 의도대로 동작.
- **난이도**: **S**(touch 주기 2곳 + 정산 weight 1줄 + 테스트).

### P0-4. 스톨 워치독 (무출력 감지 → kill → tail 보존)

- **LoopForge 근거**: `internal/procwatch/procwatch.go` ①패키지 주석: "a command that stops printing is killed, and the error keeps only the last lines"(procwatch.go:1-8), ②`Options.Stall`(60-68) "kills the command after this long without any output", ③`watchStall`(182-200, tick=`min(stall/4,1s)`), ④`tailLines=20`, `progressEvery=10s`, `waitDelay=5s`, ⑤에러 문구가 **이유(exit/stall/timeout)를 구분**하고 tail을 중복 출력하지 않음(80-84).
- **우리 결손(실측)**: `src/backend/agentRunner.ts` — `setTimeout` **0건**. 유일한 상한은 REST 폴백의 `for round < 6`(573)이고, `agy` spawn 경로는 무한 대기 가능. 상위에서 `hc wait 180s`가 있으나 이는 **hc 세션 상태** 기준이고, `agy` 자식이 출력 없이 멈춘 경우를 잡지 못한다.
- **적용 지점**: `src/backend/agentRunner.ts`(`spawn` 래퍼에 stall 타이머), `scripts/dispatch.ts`/`herdr-quad-launch.ts`(워커 watchdog 공통 유틸로 승격).
- **구현 스케치**: 출력 스트림마다 `lastOutputAt` 갱신 → 4Hz 체크, `now-last>STALL_MS(기본 120000)`이면 `SIGTERM` → 5초 후 `SIGKILL` → 에러에 `stall(120s)` + **마지막 20줄**(리댁션 적용) 보존. 절대 상한 `MAX_TURN_MS`(기본 1,200,000) 별도.
- **기대 효과**: 행 걸린 1턴이 TTL·일일 예산(`HERDR_AGY_TURN_BUDGET` 20턴)을 태우는 것을 차단. P0-3의 고아 발생원 제거와 시너지.
- **난이도**: **S~M**(유틸 80줄 + 2개 호출부).

### P0-5. 시크릿 리댁션 (기록·로그·에러 문구)

- **LoopForge 근거**: CHANGELOG 0.4.0 — "Run logs and telemetry redact **every environment variable ending in `_API_KEY`, `_TOKEN`, `_SECRET` or `_PASSWORD`** ... used to appear in clear text ... **Rotate a key that ran an SOP role before this release**"; `procwatch.Options.Redact`("scrubs secrets from every line before it is kept or reported", procwatch.go:67-68, 273-274); 저장소에 `.gitleaks.toml` 운영.
- **우리 결손(실측)**: `recordToolOutcomeSafe(... errorSnippet: String(output['error']).slice(0, 300) ...)`(agentRunner.ts:660-671) — 도구 출력에 키가 있으면 DB에 그대로. `appendLog`는 명령/오류 원문 노출. `agentRunner.ts:486,531`은 API 키를 **URL 쿼리**에 넣는다(에러 메시지에 URL이 섞이면 유출 경로).
- **적용 지점**: 신규 `src/decision/redact.ts`, 호출부 3곳(`agentRunner.ts` errorSnippet/appendLog, `.agents/hooks/dg-hook.ts` collect, `transcriptMapper.ts` `errorSnippet`), 그리고 `dg.ts` 출력.
- **구현 스케치**: 정규식 세트 — ①`(?:[A-Z0-9_]+_)?(?:API_KEY|TOKEN|SECRET|PASSWORD)=...` → `$1=***` ②`Bearer\s+[A-Za-z0-9._\-]+` ③`[?&](?:key|api_key|access_token)=[^&\s]+` ④URL userinfo `://[^:@/\s]+:[^@/\s]+@`. 적용 후 길이 300자 절단. **fail-closed 금지**(리댁션 실패로 수집을 막지 않음).
- **기대 효과**: SSOT·TUI 로그·LESSONS 복사본으로 키가 퍼지는 경로 차단. 비용 0에 가까운 보험.
- **난이도**: **S**(40줄 + 단위 테스트 4케이스).

### P0-6. 검증 verdict 구조화(fail-closed) + 실패 시 `loop-retro` 자기서술

- **LoopForge 근거**: ①`domain/run.go:172-184` `GateResult{Decision, Reason, ActionRequired, Summary, Findings[]{Severity,Title,Evidence}}` — decision enum `pass, rework, fail, human`; ②`engine/gate_submit.go`(`gateResultPath`·`readGateResult`·`__agentflow_missing_gate_result__` 마커) — **결과 파일이 없으면 통과 불가**; ③`engine/observability.go:99-215` `collectLoopRetroSignals`+`buildLoopRetro` — 실패/에피소드 종료 시 "신호(agent.completed·게이트 통과/실패·툴 finish·자기수정 진입) + 문제 + 권고"를 마크다운 아티팩트로 남긴다.
- **우리 결손(실측)**: Neon 검증 결과는 `.verify/*.md`의 `[PASS]/[FAIL]` **자유 텍스트**. `dg backprop`은 브리프 파일명·본문의 `fork_id` 결속(계획 §4.6.2)에 의존하며, 서식이 어긋나면 판정 자체가 불가 → **조용한 누락**(FAIL인데 backprop 미실행) 위험. 실패 시 구조화 기록도 없다.
- **적용 지점**: `.verify/verdict-<fork>.json` 계약(스키마 + 스키마 검증 스크립트), `src/decision/dg.ts`(`backprop --verdict <file>` 또는 `gate --verdict-file`), `.herdr/roles/verifier.md`(출력 계약에 JSON 필수화), 실패 종료 경로(`dg close --outcome fail`)에 `loop-retro` 생성.
- **구현 스케치**:
  - JSON: `{"fork_id":"fk_...","decision":"pass|fail|rework|human","reason":"...","findings":[{"severity":"P0|P1","title":"...","evidence":"path:line"}],"artifacts":["..."]}`.
  - 규칙: ①`decision=pass`는 `findings`가 **비었거나 severity≤P1만** ②`fail`은 `evidence` 1건 이상 ③파일 없음/JSON 파싱 실패/필드 누락 → **human 에스컬레이션**(pass 불가, fail-closed).
  - `loop-retro`: `dg close --outcome fail` 시 `.verify/retro-<fork>.md`에 ①시도 횟수·마지막 오류 ②원인 enum ③도구 실패 상위 5건 ④다음 시도 권고 1~3줄 자동 생성(dg가 DB에서 조회).
- **기대 효과**: "근거 없는 PASS"와 "형식 오류로 인한 FAIL 누락"을 동시에 차단. backprop이 실제로 발동하는 비율을 측정 가능(현재는 **미측정**).
- **난이도**: **M**(스키마+검증 60줄, dg 옵션, 역할 계약 문구, retro 생성 80줄).

---

## 6. P1 — 중기 도입 검토

| # | 항목 | LoopForge 근거 | 우리 적용 지점 | 기대 효과 | 난이도 |
| --- | --- | --- | --- | --- | --- |
| P1-1 | **retro 신호 → 규칙 후보 생성**(자동 적용 금지) | `runeval/facts.go:18-113`(핑퐁 `reject/retry/rework` 태깅, `ToolRepeats` 상위 12, `Errors` 상위 12, execution/wall 분리), `domain/run_eval.go:85-127` | `dg compact`/`dg report`에 동일 집계 추가 → ICM·LESSONS **후보 diff** 출력. `runeval/apply.go`식 자동 변조는 **금지** | 실패 패턴이 문서화되어 다음 세션이 같은 함정 회피 | M |
| P1-2 | **비용 계정**(캐시 읽기/쓰기 분리, unknown≠0) | `domain/token_pricing.go`(모델별 Input/Output/CacheRead/CacheWrite), `docs/token-pricing.md`("未收录公开价 ... 显示为未识别", 커버리지 표기), `run.go:186-197`(`CostStatus: reported/estimated/unknown`) | `decision_events`에 `cost_usd`(또는 `metadata_json`), `roster.json`의 프로필별 단가 → **EV = p/cost** 라우팅 | "정확도 1%p vs 비용 10배" 비교 가능. 저가 모델 승격 임계 도출 | M |
| P1-3 | **실행/대기 시간 분리** | `domain/run_timing.go` `ComputeRunTiming`(노드 실행 구간 합집합, 재시도 포함, 병렬 중복 제거, `WaitingMs`) | `forks`의 `created_at_ms`/`last_touch_ms`/`closed_at_ms`로 (열린 구간 합집합) vs wall 계산하는 `dg stats --timing` | `hc wait`·휴먼 게이트가 병목인지 수치로 판별 | S~M |
| P1-4 | **아티팩트 핸드오프 계약** | `engine/artifacts.go:24` `materializeInputs`, `ArtifactContract{name,path,mediaType,required}`, sha256 | `.herdr/roles/*.md`에 노드별 `artifacts:` 선언, 디스패처가 전달 전 존재·해시 검증 | 계층 간 인계가 "채팅 히스토리"가 아닌 **파일 계약**으로 고정 | M |
| P1-5 | **keyed lock + 세대/시도 펜싱** | `engine/parallel_exec.go:10-45` — "one execution per (run,node)", "**one CLI invocation per (workspace owner, agent)**", 락 참조 카운팅; `node_outcome.go:37-48` `shouldCommitNodeOutcome` | worktree 2개에 동일 역할 워커가 겹치지 않도록 `(worktree, role)` 락 파일(`.herdr/locks/<hash>.lock`, `O_EXCL`+stale 판정), `dg close`에 `--attempt <n>` 추가 | 병렬 hc 실행에서 같은 체크아웃 동시 수정·늦은 판정 덮어쓰기 차단 | M |
| P1-6 | **워크스페이스 체크포인트/복원** | `runtime/workspace_checkpoint.go`(12MB 인라인 상한/512MB 청크, `.agentflow`·`node_modules`·`.cache` 제외, "복원할 수 없는 아카이브는 삭제를 승인하지 않는다") | `git -C <worktree> diff`+`status`를 `.herdr/checkpoints/<run>.tgz`로 저장 후 worktree 회수, 필요 시 재적용 | **worktree 최대 2** 제약 완화(회수→복원) | M~L |
| P1-7 | **재작업 예산 소진 → 사람 파킹** | `node_outcome.go:68-80`("返工预算耗尽，等待人工决策", 승인=현 결과 수용) | `herdr-quad-launch.ts` 무진행 3회 → `fail` 대신 `waiting_human` 상태 + 사용자 보고 | 자동 `fail`이 라우팅 가능한 판정을 인프라 한도로 덮는 문제 제거 | S |

---

## 7. Skip (도입 비권장) — 이유 명시

| 요소 | 왜 우리에게 부적합한가 |
| --- | --- |
| **플랫폼 전체(Go 293k줄 + MySQL + Docker 샌드박스 + 웹 UI + 임베디드 88MB)** | 우리 규모(13.8k줄 TS, 외부 의존성 0, 단일 호스트, TUI)와 100배 차이. 도입 = 제품 교체 |
| `internal/repo`(MySQL/gorm)·`migrations/000~038`(수동 적용 체계) | 우리 SSOT는 WAL SQLite 단일 파일. 마이그레이션 이중화는 Split-Brain 재도입 |
| `internal/httpapi`·`web/`·`chatbot/` | 우리는 TUI + `hc` CLI가 인터페이스. HTTP 계층은 유지 비용만 추가 |
| `internal/runner`(원격 실행기·CLI 로그인 writeback)·`managedcli`(CLI 설치/업데이트) | 단일 머신·고정 바이너리(`agy`, `pi`) 전제. 설치 관리자는 공격면만 확대 |
| `internal/schedule`·`botinteraction`·`notification`·`preview`·`cronexpr` | 스케줄/봇/프리뷰는 이번 오케스트레이터 범위 밖(플랫폼 기능) |
| `internal/gatemcp`·`cmd/agentflow-mcp` **구현체** | MCP 서버를 띄우는 방식은 우리 훅(`PreToolUse/PostToolUse`)·`dg` CLI 계약과 중복. **개념(구조화 GateResult)만** P0-6으로 채택 |
| `internal/knowledge`(내장 지식 검색) | 별도 저장소·임베딩 필요. 우리는 ICM/LESSONS로 이미 목적 달성 |
| `runeval/apply.go` **자동 적용**(워크플로 그래프·에이전트 프롬프트 자동 변조) | 판정 통계가 프롬프트를 스스로 바꾸면 회귀 원인 추적 불가. **사람 승인 후 후보 반영**만 허용(P1-1) |
| Docker 샌드박스 격리 모델 | 우리는 `git worktree`+읽기전용 훅 가드로 격리. Docker는 기동 비용(수 초~수십 초)이 턴 비용보다 큼 |
| `third_party/`, `local/`(레거시 loopforge-cli) | 레거시·서드파티 번들, 분석 대상 아님 |

---

## 8. 미확인 / 판단 필요 (정직 표기)

1. **실행 검증 안 함**: LoopForge를 빌드·기동·e2e 실행하지 않았다(Docker+MySQL+이미지 다운로드 필요). 모든 근거는 **정적 코드·문서 읽기**다. 따라서 "그들의 동작이 문서대로 구현됐다"는 주장은 **부분 검증**(코드 경로 존재 + 테스트 파일 존재) 수준이다.
2. **우리 P0 효과의 정량 추정 없음**: 절감 턴 수는 계획 §2.2 시나리오에 기반한 **추정**이며, 우리 저장소 실측 로그로 검증되지 않았다. 검증 방법: P0-1/P0-2 적용 후 `decision_events`에서 `cause=no_result|maxturns` 비율 2주 측정.
3. **P0-3의 실제 오염도 미측정**: 현재 DB(`~/.local/state/gemini-trick/decision.db`)에 `source='ttl_orphan'` 표본이 몇 건인지 확인하지 않았다. 확인 명령: `sqlite3 <db> "select source,count(*) from decision_events group by source;"`(읽기 전용). 이 값이 0에 가까우면 P0-3은 우선순위를 P1로 낮춰도 된다.
4. **P0-4 도입 형태 결정 필요**: 스톨 감지를 ①`agentRunner.ts` 내부 ②`dispatch.ts` 공통 래퍼 ③`dg wrap` 내부 중 어디에 둘지 결정 필요(③은 모든 워커에 자동 적용되지만 `dg` 책임이 커짐).
5. **P1-2 비용 모델**: 우리가 쓰는 모델(Gemini 계열·`pi`/`dh` 경유)의 공식 단가를 이번에 **검증하지 않았다**. LoopForge의 `token_pricing.go` 표는 그들 계정 기준이므로 그대로 복사 금지.
6. **P0-6 verdict JSON 스키마 위치**: `.verify/`(작업 산출물) vs `.herdr/`(계약) 중 어디를 SSOT로 할지 미정. `.verify/`는 git 미추적(`git status` 상 `?? .verify/`)이므로 계약 파일은 `.herdr/`가 안전.

---

## 9. 다음 행동 제안 (승인 필요)

1. **P0-1 + P0-5 먼저**(각각 S, 서로 독립, 테스트 가능) → 표본 정직성·키 유출 두 축을 즉시 개선.
2. **P0-3 하트비트**(S) — `ttl_orphan` 실측 건수 확인 후 진행 여부 결정(§8.3).
3. **P0-2**(S~M) — 원인 enum이 P0-1/P0-3의 결과를 분류하는 그릇이므로 1~2 직후.
4. **P0-4·P0-6**(M) — 같은 마일스톤.
5. P1은 비용 계정(P1-2) → 시간 분리(P1-3) → 아티팩트 계약(P1-4) 순.

---

## 부록 A. 인용 원문(발췌)

- `internal/procwatch/procwatch.go:1-8` — "Package procwatch runs the long external commands that prepare a workspace ... so a slow step is visible and bounded instead of silent: output is read as it arrives, progress reaches an observer carried on the context, **a command that stops printing is killed**, and the error keeps only the last lines of output."
- `internal/procwatch/procwatch.go:60-62` — "Stall kills the command after this long without any output. Zero disables it."
- `internal/engine/node_outcome.go:109-117` — `case "loop", "reject", "fail", "human": ... return "fail"`
- `internal/engine/node_outcome.go:68-80` — "上游节点 %s 返工次数已用尽（MaxReworks=%d）... **返工预算耗尽，等待人工决策**"
- `internal/engine/node_outcome.go:251-264` — `requeueInterruptedNode`: "沙箱执行中断，等待恢复" (실패 아님)
- `internal/engine/observability.go:159-163` — "执行器退出 0，但 stream-json 没有 `type:result` / `agent.completed`（**协议中断，不是门禁失败**，也不要先当成 max-turns）"
- `internal/domain/run.go:172-178` — `type GateResult struct { Decision string ... }` (pass, rework, fail, human)
- `CHANGELOG.md:26` — "Run logs and telemetry redact every environment variable ending in `_API_KEY`, `_TOKEN`, `_SECRET` or `_PASSWORD` ... **Rotate a key that ran an SOP role before this release**"
- `docs/token-pricing.md` — "未记录模型、未收录公开价、只有总 Token 而没有输入输出分项，均不能推算完整费用 ... **不把未知显示成免费**"
- `internal/runeval/facts.go:18` — `maxToolRepeats = 12`, `maxDigestEvents = 400`, `maxFactInput = 800`
- `internal/runtime/workspace_checkpoint.go:15-17` — `WorkspaceCheckpointMaxBytes = 12 << 20` / "A bounded archive that cannot be saved must never authorize workspace deletion."

## 부록 B. 임시 클론 정리

```
$ rm -rf /tmp/loopforge-inspect-52514
$ ls -d /tmp/loopforge-inspect-* 2>/dev/null || echo "no leftover"
```
(실행 결과는 §1 표의 "임시 클론" 행과 함께 확인 — 삭제 완료)
