# 수석 아키텍처 심층 분석 및 통합 설계안 — `Tencent/LoopForge` × `decision-orchestrator`

> **Status: Historical Architecture Reference (Pre-v2)** — `decision-orchestrator` and `src/decision/*.ts` references describe the retired Node v1 design. Rust v2 now lives in `crates/dgate-core` and `crates/dgate-cli`; start at the [Docs Hub](./README.md).

- **작성**: `w-agy-loopforge` (수석 아키텍트 · 보안/동시성 · 교차 리뷰)
- **수신**: 메인 오케스트레이터(리드, `t165`)
- **기준선**:
  - 로컬 저장소 `HEAD` 기준 실측 (`node --test tests/*.test.ts` → **59/59 PASS**, `tsconfig.json` `erasableSyntaxOnly: true`, 외부 의존성 0개)
  - 1차 분석서 [loopforge-analysis.md](./loopforge-analysis.md) 교차 검증
  - `gh api` 표적 열람한 LoopForge 원문: `internal/engine/node_outcome.go`, `parallel_exec.go`, `node_execute.go`, `observability.go`, `gate_submit.go`, `internal/procwatch/procwatch.go`, `internal/domain/run.go`, `token_pricing.go`, `run_timing.go`, `internal/runtime/process.go`, `command_binding.go`
  - 로컬 실 DB 확인: 현재 머신 기본 경로(`~/.local/state/gemini-trick/decision.db`) 미존재 (`no decision.db`) — 프로덕션 오염 없는 클린 상태

---

## 0. 핵심 결론 (Executive Summary)

1. **1차 분석의 큰 방향("통계 라우팅은 우리 자산 유지 · 실행 수명주기 정직성만 이식")은 타당하나, 세부 설계에 치명적 결함 4건과 미발견 현행 버그 3건이 존재한다.**
   - **결함 1 (P0-3 생존 편향 부활)**: `ttl_orphan` 가중치를 `0.25`로 낮추거나 제외하면 성공률 50%인 크래시 도구의 사후평균이 $\hat{p}=0.800 \ge 0.70$으로 둔갑해 `sharp`로 직행한다. **`ttl_orphan`은 `weight=1.0` 엄격 유지**, 대신 외인성 정상 중단(`interrupted`)만 분리하고 진전 연동 하트비트로 오정산을 막아야 한다.
   - **결함 2 (P0-1 로직 모순 & explore 충돌)**: "4조건 중 2개 이상 불충족"은 명백한 오류(단일 AND 게이트여야 함)이며, 현행 `explore` sharp 워커(`scripts/dispatch.ts:327` (pre-v2; current Rust equivalent: `crates/dgate-cli` `dispatch`), [explore.md:17](../.herdr/roles/explore.md#L17))는 파일 쓰기 도구 없이 stdout으로 보고하므로 무조건 `--require-artifact`를 걸면 `explore`가 100% 자폭한다.
   - **결함 3 (P1-2 `EV = p / cost` 역전)**: 단순 비율 `p/cost`는 95% 실패하는 초저가 모델을 1등으로 뽑고 정액/미상(`cost=0`) 버킷에서 $0$ 나눗셈 폭발을 일으킨다. **기대 총비용 최소화 기반 동적 임계치 $\theta_{\text{sharp}}$** 로 대체해야 한다.
   - **결함 4 (P1-3 시간 분리 오산)**: `forks`에는 `last_touch_ms` 단일 타임스탬프만 있어 LoopForge `ComputeRunTiming` 같은 실행/대기 분리가 불가능하다(Phase B에서 구간 이벤트 필요).
2. **현행 코드 실측으로 추가 적발한 동시성·보안 버그 3건**:
   - **Bug A (`src/decision/dg.ts:535-551` (pre-v2; current Rust equivalents: `crates/dgate-cli` `wrap` and `crates/dgate-core` engine transactions))**: `dg wrap`이 `recordToolOutcome`과 `closeFork`를 **분리된 2개 트랜잭션**으로 실행하며 `record`를 먼저 친다 → 중간에 `settleOrphans`가 먼저 닫아도 `stats_summary`에 `ttl_orphan` + `wrap` **이중 표본**이 박힌다.
   - **Bug B (`src/decision/engine.ts:639-660` (pre-v2; current Rust equivalent: `crates/dgate-core` engine transactions), `src/decision/engine.ts:694-712` (pre-v2; current Rust equivalent: `crates/dgate-core` engine transactions))**: `settleOrphans`·`closeFork`·`backpropFork`가 `SELECT`를 `BEGIN IMMEDIATE` 밖에서 읽고 `UPDATE ... WHERE status='open'`의 `changes === 1`을 검증하지 않아 동시 호출 시 유령 표본을 기록한다(TOCTOU).
   - **Bug C (`src/backend/agyStreamMapper.ts:439-444` (pre-v2; current Rust equivalent: `crates/dgate-core` redaction/telemetry), `src/backend/agentRunner.ts:486,531` (pre-v2; current Rust equivalent: `crates/dgate-core` secret redaction))**: URL 쿼리 `?key=` 외에 `agyStreamMapper`의 `tool_info.output` 로그 경로가 리댁션 누락 목록에서 빠져 있었다.
3. **실행 해법**: **외부 의존성 0 · DDL 무변경(Phase A) · 59개 기존 테스트 무파괴** 조건하에 3개 PR(`PR-A1 보안+REST 타임아웃` → `PR-A2 원자적 Fencing+dg wrap 워치독/하트비트/산출물 계약+원인 분류` → `PR-A3 Fail-Closed Verdict+dg retro`)로 즉시 착수한다.

---

## 1. 1차 분석(`.verify/loopforge-analysis.md`) 비판적 교차 검증

### 1.1 P0 6건 교차 검증 매트릭스

| 항목 | 1차 분석 판정 | 수석 아키텍트 판정 | 과대/과소/부작용 및 원문 대조 근거 |
| :--- | :---: | :---: | :--- |
| **P0-1** `exit 0 ≠ 성공` | P0 (S) | **타당 · 설계 오류 2건 교정 필수** | ① "4조건 중 2개 이상 불충족→ok=0"은 치명적 버그(exit0+0바이트 파일=1개 불충족인데 통과됨 → **단일 AND 게이트** 필수). ② `explore` sharp 워커는 `--tools read,grep,find,ls`라 파일 생성 불가(`scripts/dispatch.ts:327,346` (pre-v2; current Rust equivalent: `crates/dgate-cli` `dispatch`)) → 모드 분리(`artifact` vs `stdout/stream`) 필수. ③ LoopForge `node_execute.go:346-349`는 `without a terminal result` 시 재실행 대신 산출물 게이트로 넘기는 정밀 로직임. |
| **P0-2** 실패 원인 분류/억제 | P0 (S~M) | **타당 · `stall`/`config` 누락 교정** | ① 1차 분석의 `NOT_RETRYABLE`에 **`stall`/`timeout`**(`procwatch.go:154` `StoppedError`)이 빠짐 — 스톨 재시도가 가장 비싼 낭비. ② `config_error`(PATH/플래그/401)가 `stats_summary`와 `__GLOBAL__` `p` 및 `consecutive_errors`를 오염시키는 부작용 미고려 → **EWMA 격리** 필요. ③ 문자열 `includes()` 단독 분류는 `src/backend/transcriptMapper.ts:174` (pre-v2; current Rust equivalent: `crates/dgate-core` failure classification)의 소스코드 오탐 위험 → 신호/종료코드 우선 분류. |
| **P0-3** 중단 ≠ 실패 (`w=0.25` 제안) | P0 (S) | **★ 위험한 부작용 — `w=0.25` 기각** | **생존 편향 부활**(§1.3 수리 증명). LoopForge `node_outcome.go:256-269`의 `requeueInterruptedNode`는 스톨/크래시가 아니라 **외인성 제어 중단(Pause/SIGTERM)** 임. 또한 `hc wait 180s×3=540s`는 코딩/리드 워커([lead.md:45](../.herdr/roles/lead.md#L45), TTL 3600s) 기준이며 `herdr-quad-launch.ts`에 실제 대기 루프가 아직 없어 하트비트는 `dg wrap` 내부에 둬야 실효. |
| **P0-4** 스톨 워치독 | P0 (S~M) | **과소평가(함정 3건 적발)** | ① 현재 `dg wrap`은 `stdio: ['inherit','inherit','inherit']`(`src/decision/dg.ts:526` (pre-v2; current Rust equivalent: `crates/dgate-cli` `wrap`))라 바이트 관측 자체가 불가 → 비동기 `spawn` + 파이프/라인버퍼 전환 필수. ② **좀비 하트비트 역효과**: 스톨 상태에서 `dg touch`만 주기 발사하면 고아 TTL이 영원히 만료되지 않음 → **출력 진전 연동 touch** 필수. ③ LoopForge `watchStall`은 `min(stall/4, 1s)` = 1s(**1Hz**)이지 4Hz가 아님(`procwatch.go:184` (LoopForge source; pre-v2 local comparison was `src/decision/engine.ts`, now `crates/dgate-core`)). |
| **P0-5** 시크릿 리댁션 | P0 (S) | **과소평가(원천 제거 & 누락 경로)** | ① `agentRunner.ts:486,531` `?key=`는 정규식 마스킹 전에 **`x-goog-api-key` 헤더로 원천 제거**해야 함. ② LoopForge `process.go:205`·`command_binding.go:40`의 **실제 env 값 스크러빙 + 자식 env 제거**가 정규식보다 강력. ③ `agyStreamMapper.ts:439,444`(`tool_info.output` 로그) 및 `forks.metadata_json` 경로가 1차 목록에서 누락됨. |
| **P0-6** 구조화 verdict + retro | P0 (M) | **부작용 2건 교정 필수** | ① `decision=pass`에 `severity<=P1` findings 허용은 치명적 퇴행([verifier.md:20](../.herdr/roles/verifier.md#L20)과 충돌 → **P0/P1 findings 존재 시 PASS 불가**). ② `dg close --outcome fail`의 `.verify/` 자동 파일 생성은 DB CLI의 워킹트리 오염 부작용 → **`dg retro` opt-in 분리** + SSOT 경로는 **`.herdr/verify/<fork_id>-verdict.json`** 확정. |

### 1.2 P1 7건 교차 검증 매트릭스

| 항목 | 1차 분석 판정 | 수석 아키텍트 판정 | 교정 및 실제 통합 판단 |
| :--- | :---: | :---: | :--- |
| **P1-1** retro→규칙 후보 | P1 (자동적용 Skip) | **정확 (Skip 유지)** | `apply.go` Skip 타당. 집계는 `dg compact`가 아닌 읽기전용 **`dg report`** 로 분리. |
| **P1-2** 비용 계정 & `EV=p/cost` | P1 (M) | **수식 오류 교정** | `token_pricing.go`의 `CostStatus(unknown≠0)`·캐시 분리는 채택. 단 `EV=p/cost`는 저품질·무료 모델 편향으로 사용 불가 → **기대 총비용 $\theta_{\text{sharp}}$**(§3.2)로 교정. |
| **P1-3** 실행/대기 시간 분리 | P1 (S~M) | **구현 불가 오산 적발** | `forks`의 `created_at_ms`/`last_touch_ms`/`closed_at_ms`만으로는 실행/대기 분리 불가(`run_timing.go`는 구간 이벤트 로그 기반). **Phase B `fork_intervals` 이관**. |
| **P1-4** 아티팩트 핸드오프 | P1 (M) | **Phase B 적정** | 현 탐색 워커는 stdout 기반이므로 `coder`/`verifier` 간(`brief`+`diff`+`verdict`)부터 단계 적용. |
| **P1-5** keyed lock + fencing | P1 (M) | **★ 과소평가 — Phase A 격상!** | **`dg.ts:535-551` & `engine.ts:639,694`의 실체 버그(이중 기록·TOCTOU)** 발견! 파일 락은 크래시 잔존 위험 → **SQLite 원자적 Fencing + Cooperative Lease**로 Phase A 즉시 수정(§2). |
| **P1-6** 워크스페이스 체크포인트 | P1 (M~L) | **과대설계 — Git 네이티브 축소** | 12MB `.tgz` 대신 이미 `git worktree` 기반이므로 `git diff` + untracked patch(수 KB)로 무손실 회수/복원. |
| **P1-7** 재작업 소진→사람 파킹 | P1 (S) | **과소평가 — `Phase A` 연동** | `rework` 예산 소진이나 모호한 에스컬레이션(`human`)을 `fail(ok=0)`으로 닫으면 `p` 오염. Phase A에서는 `rerouted`+`metadata`로, Phase B에서는 `waiting_human`으로 분리. |

### 1.3 집중 해부: P0-3과 생존 편향(Survivorship Bias)의 수리적 검증

우리 `plan-r2.1.md §4.6` (pre-v2 local plan archive)과 `src/decision/engine.ts:631-634` (pre-v2; current Rust equivalent: `crates/dgate-core` orphan settlement)이 `ttl_orphan`을 `ok=0, weight=1.0`으로 정산하도록 규정한 본질적 목적은 **성공만 기록되고 실패/크래시/무응답이 탈락하는 생존 편향 차단**이다.

1차 분석 §5 P0-3이 제안한 **`ttl_orphan` 가중치 `weight = 0.25` 또는 제외(`w = 0`)** 가 왜 위험한지 `engine.ts:245-261` 공식으로 직접 대입해 보자:

$$\hat{p}(w) = \frac{M_0 \cdot p_{\text{hier}} + S}{M_0 + S + F_{\text{normal}} + w \cdot F_{\text{orphan}}}$$

| 시나리오 (실제 성능) | $w = 1.0$ (현행 · 정직) | $w = 0.25$ (1차 분석 제안) | $w = 0.0$ (표본 제외) | 판정 |
| :--- | :---: | :---: | :---: | :--- |
| **정상 상태 근사**: 성공 10건, 크래시 고아 10건 (`p_true = 0.50`) | **0.500 (`split`)** | **0.800 (`sharp`!)** | **1.000 (`sharp`!)** | **$w \le 0.25$ 시 50% 크래시 도구를 계속 `sharp` 직행** |
| **콜드스타트** (`file_read`, $p_0=0.94, M_0=6$): 연속 3건 크래시 고아 | **0.627 (`split`)** | **0.836 (`sharp`!)** | **0.940 (`sharp`!)** | **$w=0.25$면 3연속 크래시 후에도 `sharp` 유지** |
| **50승 축적 후 급락**: $S \approx 10.9$ 상태에서 고아 5연속 발생 | **0.685 (`split`)** | **0.897 (`sharp`!)** | **0.999 (`sharp`!)** | **급성 런타임 회귀 탐지 불능** |

더욱이 LoopForge 원문(`node_outcome.go:215-269` (LoopForge source excerpt; pre-v2 archive reference)) 확인 결과, LoopForge가 `requeueInterruptedNode`로 실패 집계를 면제하는 대상은 **오직 계획된 제어 중단(`PauseRequested`, `CancelRequested`, `ExecutionInstanceShutdown`)** 뿐이다. 무응답 스톨이나 타임아웃은 `nodeFailedAt` → `failed`로 정식 실패 처리한다.

**수석 아키텍트 확정 원칙 (중단 vs 크래시·고아 엄격 분리)**:
1. **진짜 고아/크래시 (`abandoned`, `closed_by='ttl'`)**: **무조건 `ok=0, weight=1.0, source='ttl_orphan'` 유지** (생존 편향 원천 차단 + 기존 `tests/decision-engine.test.ts:419-421` (pre-v2 test; current Rust equivalent coverage lives under `crates/dgate-core` tests) 정합).
2. **정상 진행 중 장기 워커 보호**: 페널티를 깎는 대신 **`dg wrap` 내부의 진전 연동 하트비트(`dg touch`)** 로 TTL 연장.
3. **외인성 정상 중단 (`interrupted`)**: `SIGTERM`/`SIGINT`/상류 리셋에 의한 취소만 `ok=0`을 찍지 않는 별도 경로(`rerouted` + `close_cause:'interrupted'`, 상한 2회)로 분리.

---

## 2. 상태전이 & 동시성(Fencing · Keyed Lock · Heartbeat) 통합 아키텍처

### 2.1 현행 코드에서 실측 적발한 동시성 버그 3건

1. **`dg wrap` 비원자적 2-트랜잭션 이중 오염 (`src/decision/dg.ts:535-552` (pre-v2; current Rust equivalent: `crates/dgate-cli` `wrap`))**:
   - 현재 `cmdWrap`은 `recordToolOutcome` 커밋 완료 후 별도 호출로 `closeFork`를 실행한다. 자식 프로세스가 10분 이상 걸려 타 프로세스의 `settleOrphans`가 먼저 해당 fork를 `abandoned`(`ttl_orphan`, `ok=0`)로 닫아버려도, 자식 종료 시 `recordToolOutcome`은 **`forks.status`를 확인하지 않고 `stats_summary`와 `decision_events`에 또 1건을 커밋**한 뒤 `closeFork`에서만 예외를 삼킨다.
2. **`settleOrphans` · `closeFork` · `backpropFork`의 TOCTOU 레이스 (`src/decision/engine.ts:639-660, 694-712, 775-787` (pre-v2; current Rust equivalent: `crates/dgate-core` engine transactions))**:
   - 세 함수 모두 `SELECT`를 `BEGIN IMMEDIATE` 진입 **이전에** 수행하고, 내부 `UPDATE forks SET ... WHERE fork_id = ? AND status = 'open'`의 **`changes === 1` 여부를 검사하지 않고** 곧바로 `updateStatsInTx`와 `INSERT INTO decision_events`를 실행한다. 두 프로세스가 동시에 `settle-orphans` 또는 `close`를 실행하면 동일 fork에 대해 표본이 2배로 부풀어진다.
3. **`inherit` stdio와 `nowMs` 시계 결합**:
   - `dg wrap`이 `stdio: 'inherit'`라서 바이트 진전 감지가 불가하며, DB 시계(SQLite `unixepoch` 등) 도입 시 기존 단위테스트(`tests/decision-engine.test.ts:398-422` (pre-v2 test; current Rust equivalent coverage lives under `crates/dgate-core` tests))의 결정론적 `nowMs` 주입 인터페이스를 반드시 유지해야 한다.

### 2.2 통합 상태기계 (State Machine — Phase A DDL 무변경 호환)

Phase A에서는 기존 `forks.status` CHECK 제약(`'open' | 'ok' | 'fail' | 'abandoned' | 'rerouted' | 'backprop_fail'`)을 건드리지 않고, `forks.metadata_json`의 규약 필드(`gen`, `attempt`, `close_cause`, `rework_count`, `waiting_human`)로 세분 상태를 표현한다. (Phase B에서 `interrupted`, `waiting_human`을 1급 CHECK 컬럼으로 승격.)

```mermaid
stateDiagram-v2
    [*] --> open : "issueFork (gen=1, attempt=1)"

    open --> open : "dg touch (progress-gated, last_touch_ms 갱신)"
    open --> open : "bumpAttempt (attempt+=1, gen 유지)"

    open --> ok : "commitWrap/close (fenced: gen==cur AND status==open, ok=1)"
    open --> fail : "commitWrap/close/stall (fenced: gen==cur AND attempt==cur, ok=0, w=1.0)"
    open --> rerouted : "explore write-need OR interrupted (fenced, EWMA 미반영)"
    open --> abandoned : "settleOrphans (now-last_touch>ttl AND changes==1, ok=0, w=1.0)"
    open --> waiting_human_meta : "verdict=human / rework budget exhausted (open+metadata 또는 rerouted, EWMA 오염 금지)"

    ok --> backprop_fail : "dg backprop (verdict=fail/rework, ok=0, w=2.0, neon_verdict=fail)"
    open --> backprop_fail : "dg backprop (open 직통 verifier fail, ok=0, w=2.0)"

    fail --> [*]
    rerouted --> [*]
    abandoned --> [*]
    backprop_fail --> [*]
```

> **주의**: `waiting_human_meta` 상태는 Phase A에서 `forks.status = 'rerouted'`, `closed_by = 'verifier' | 'lead'` (단, `db.ts` CHECK 제약 및 `CLOSE_BY_REROUTED`와 호환되게 Phase A는 `closed_by = 'dispatcher'` + `metadata_json.close_cause = 'waiting_human'`, 또는 `open` 상태 유지 + `ttl_ms` 연장 후 사용자 개입 대기) 중 선택해야 한다. **Phase A에서는 `status='open'` + `metadata_json.waiting_human=true` + TTL 정지(`last_touch_ms` 또는 `settleOrphans`에서 `waiting_human` 예외, 단 최대 7일 상한)** 를 사용하면 `CLOSE_BY_REROUTED` 계약도 안 깨고 사용자 승인 후 `ok`/`backprop_fail`로 닫을 수 있어 가장 깔끔하다!

### 2.3 Fencing & SQL 트랜잭션 불변식 (`node_outcome.go` 이식)

LoopForge `shouldCommitNodeOutcome(r.Generation, attempt, success)`(`node_outcome.go:36-48` (LoopForge source excerpt; pre-v2 archive reference))를 우리 SQLite `forks` 단일 트랜잭션 불변식으로 정확히 번역한다:

1. **In-Tx 재조회 & 비교-교환 (Zero-TOCTOU Invariant)**:
   모든 상태 변경(`settleOrphans`, `closeFork`, `backpropFork`, `commitWrapOutcome`)은 반드시 `BEGIN IMMEDIATE` 내부에서 `SELECT status, metadata_json`을 다시 읽고, 조건 불충족 시 **`ROLLBACK` 후 `{ committed: false, reason }` 반환**.
2. **비대칭 Generation / Attempt Fence**:
   - **Generation (`gen`)**: 리드/디스패처가 재할당하거나 lease를 회수하면 `gen += 1`. `reqGen !== undefined && curGen !== reqGen`이면 `ok`/`fail` 불문 **전면 거부** (`stale_generation`).
   - **Attempt (`attempt`)**: 동일 fork 내 재시도 시 `attempt += 1`.
     - `outcome === 'fail' | 'rerouted' | 'abandoned'`: **반드시 `reqAttempt === curAttempt` 일치 필수** (과거 시도의 지연 실패가 새 시도를 덮어쓰지 못함).
     - `outcome === 'ok'`: `curStatus === 'open' && curGen === reqGen`이면 수용하되, 단 **동일 워킹트리에 새 시도가 이미 쓰기 작업 중일 때는 `gen`을 올리므로** `gen` 펜스가 안전하게 차단.
3. **`changes === 1` + `dedupe_key` 이중 방어선**:
   ```sql
   -- commitWrapOutcome / closeFork 단일 트랜잭션 핵심 불변식
   BEGIN IMMEDIATE;
   SELECT status, metadata_json FROM forks WHERE fork_id = ?;
   -- 1) status == 'open' && gen 일치 && (ok || attempt 일치) 검증
   UPDATE forks
      SET status = ?, closed_by = ?, closed_at_ms = ?, metadata_json = ?
    WHERE fork_id = ? AND status = 'open';
   -- 2) Node sqlite: if (res.changes !== 1) { ROLLBACK; return { committed: false }; }
   -- 3) ok/fail이고 config_error/interrupted가 아닐 때만:
   --    INSERT OR IGNORE INTO decision_events (dedupe_key = 'wrap:'||forkId||':a'||attempt, ...)
   --    if (evRes.changes === 1) updateStatsInTx(...)
   COMMIT;
   ```
   `settleOrphans` 역시 **`BEGIN IMMEDIATE` 내부에서 stale SELECT 후 `UPDATE ... WHERE fork_id=? AND status='open'` 결과 `changes === 1`일 때만 `updateStatsInTx` 및 `decision_events` 삽입**한다.

4. **DB 시계와 테스트 결정론의 양립**:
   - 운영 경로(`nowMs === undefined`): SQLite `CAST((julianday('now') - 2440587.5) * 86400000 AS INTEGER)` (또는 `unixepoch('subsec')*1000` — SQLite 3.38+ / Node 24 내장 SQLite 지원 확인 대상)를 `BEGIN IMMEDIATE` 직후 읽어 프로세스 간 시계 편차 제거.
   - 테스트 경로(`nowMs !== undefined`): 기존 단위테스트 7의 주입 시계(`T0`, `T0+700`) 그대로 존중.

### 2.4 Keyed Lock 전략: 파일 락 대신 SQLite Cooperative Lease

LoopForge `parallel_exec.go`의 `keyedLocks`는 단일 Go 데몬 메모리 락이라 다중 CLI 프로세스(`hc`, `dg`, `dg-hook`)인 우리 구조에 맞지 않는다. 반면 `.herdr/locks/*.lock` 파일 락(`O_EXCL`)은 프로세스 SIGKILL 시 락 파일이 남아 데드락을 유발한다.

- **우리 해법 — SQLite WAL Cooperative Lease + `hc ls` Liveness 교차 검증**:
  - **동시 실행 직렬화 키 2종**:
    1. **`worktree` / `repo_scope` 키**: `coder` 워커는 이미 독립 `git worktree`를 사용하므로 서로 충돌하지 않는다. 보호 대상은 **동일 `worktree` 경로(또는 `--cwd`)에 대한 중복 `coder` 투입**이다.
    2. **`fork_id` 소유권 키**: `forks.metadata_json.lease_owner = sessionName` (`exp-2-ab12cd`), `lease_until_ms = now + leaseTtlMs`.
  - **획득 규칙 (`acquireScopeLease`)**: `dispatch.ts`가 워커 스폰 전 `forks`에서 `status = 'open'`이고 동일 `repo_dir` / `worktree`를 점유한 레코드가 있는지 단일 `BEGIN IMMEDIATE` 조회:
    - 미점유 or `lease_until_ms < dbNow` or `listHcLiveNames()`에 `lease_owner` 부재 시 → 기존 고아 정산(`settleOrphans`) 또는 `gen += 1` 탈취 후 신규 점유.
    - 살아있는 세션이 점유 중이면 → `deferred = true` (`reason: 'scope lease held by <owner>'`).
  - **장점**: 외부 파일/락 데몬 0개, WAL `BEGIN IMMEDIATE`가 원자성 보장, 크래시 복구 자동화.

### 2.5 Progress-Gated Heartbeat + Stall Watchdog 결합 설계

1차 분석은 스톨 워치독(P0-4)과 하트비트(P0-3)를 따로 설계했으나, 둘을 독립 실행하면 **스톨된 프로세스의 하트비트 타이머가 계속 `dg touch`를 날려 고아 TTL 정산까지 무력화하는 좀비 루프**가 생긴다.

- **결합 불변식 (`dg wrap` 내장 단일 감독 루프)**:
  1. `dg wrap`은 자식을 `spawn(cmd[0], cmd.slice(1), { stdio: ['inherit', 'pipe', 'pipe'], detached: true })`로 기동(POSIX 프로세스 그룹 `-pid` 생성으로 손자 프로세스까지 일괄 kill 가능).
  2. `stdout`/`stderr` 청크가 도착할 때마다:
     - 실시간으로 부모 stdout/stderr로 패스스루(UX 유지) + **마지막 20줄 링버퍼(라인별 `redactSecrets` 적용)** 갱신.
     - `lastOutputAt = Date.now()` 갱신 (`hasNewProgress = true`).
  3. **워치독 & 하트비트 단일 `1s` (1Hz) 또는 `5s` 틱**:
     - `now - lastOutputAt >= STALL_MS` (기본 `120_000`, `pi/agy` thinking 고려 역할별 오버라이드 가능) → **즉시 하트비트 중단** → `process.kill(-child.pid, 'SIGTERM')` → 5s 후 `SIGKILL` → `cause = 'stall'`.
     - `now - startedAt >= MAX_TURN_MS` (기본 `1_200_000`) → 동일 그룹 kill → `cause = 'timeout'`.
     - `hasNewProgress === true && now - lastTouchAt >= HEARTBEAT_MS` (기본 `60_000`) → `touchFork(db, forkId)` 실행, `hasNewProgress = false`.
  - **결과**: 실제 출력을 내며 40분 일하는 정상 워커는 `touch`로 생존하고, 출력 없이 120초 멈춘 워커는 하트비트가 멈추고 즉시 `cause=stall`로 사살되어 `ok=0` 정직하게 기록된다.

---

## 3. 표본 정직성 + 비용·턴 절감 ROI 극대화 설계

### 3.1 `dg wrap`의 `exit 0 ≠ 성공` & 원인 분류 체계

#### A. 3모드 성공 판정 계약 (AND Gate — 기존 테스트 12 100% 호환)
$$\text{ok}_{\text{final}} = (\text{exitCode} === 0) \land \neg\text{stalled} \land \neg\text{timedOut} \land \text{outputContractOk}$$

| `dg wrap` 계약 모드 | CLI 플래그 | 적용 대상 | 성공(`ok=1`) 조건 (전부 AND) | 실패 시 `cause` |
| :--- | :--- | :--- | :--- | :--- |
| **무계약 (하위 호환)** | (없음) | 기존 테스트 12, 일반 셸 | `exit === 0 && !stalled && !timedOut` | `exit_nonzero \| stall \| timeout` |
| **Stdout 계약** | `--require-stdout-nonempty` | **`explore` (`pi` 읽기전용)** | `exit === 0` ∧ 비공백 출력 > 0B (또는 `rerouted` 마커 시 `status='rerouted'` 분기!) | `no_result` |
| **산출물 계약** | `--require-artifact <path> [--require-nonempty]` | **`coder` / `verifier` / 리포트 태스크** | `exit === 0` ∧ 파일 존재 ∧ (`size > 0` ∧ `<= maxBytes`) | `artifact_missing \| no_result` |

> **`rerouted` 안전판 통합**: `explore` 워커가 정상 종료(`exit === 0`)하고 최종 stdout의 첫 비공백 줄이 `rerouted`([explore.md:23](../.herdr/roles/explore.md#L23))면, `commitWrapOutcome`은 `ok=0` 실패가 아니라 `status='rerouted'`, `closed_by='worker'`로 닫아 표본을 오염시키지 않고 리드 승격 신호만 반환한다. 단, `exit !== 0`이거나 `stalled`이면 `rerouted`를 무시하고 `fail` 처리한다.

#### B. 실패 원인 `FailureCause` 11종 & 통계·재시도 매트릭스

| `FailureCause` | 탐지 우선순위 / 근거 | 재시도 허용 | EWMA(`stats_summary` & `__GLOBAL__`) 반영 | `consecutive_errors` 가산 |
| :--- | :--- | :---: | :---: | :---: |
| `ok_pass` | 성공 조건 충족 | — | `ok=1, w=1.0` | **리셋 (`0`)** |
| `transient_network` | HTTP 429/502/503, `ECONNRESET`, `ETIMEDOUT` | **허용 (≤1회)** | `ok=0, w=1.0` | +1 |
| `tool_error` | 일반 도구/명령 비정상 종료 (`exit ≠ 0`) | **허용 (≤1회)** | `ok=0, w=1.0` | +1 |
| `max_turns` | `isMaxTurnsErr` (`max turns` / `reached max turns`) | **금지** | `ok=0, w=1.0` | +1 |
| `no_result` | `exit=0` + 무출력 / `without a terminal result` | **금지** | `ok=0, w=1.0` | +1 |
| `artifact_missing` | `--require-artifact` 누락 또는 0바이트 | **금지** | `ok=0, w=1.0` | +1 |
| `gate_fail` | Verifier `verdict=fail` (`dg backprop`) | **금지** | `ok=0, w=2.0` (`neon_backprop`) | +1 |
| `stall` | 워치독 `STALL_MS` 무출력 강제 종료 | **금지** | `ok=0, w=1.0` | +1 |
| `timeout` | 워치독 `MAX_TURN_MS` 절대 시간 초과 | **금지** | `ok=0, w=1.0` | +1 |
| `config_error` | `ENOENT` 바이너리, exit 2/127 CLI 오류, 401/403 인증 누락, mount 실패 | **금지 (즉시 사람/리드)** | **미반영 (감사 로그만)** — 타 프로젝트 오염 차단 | **0 (비가산)** |
| `interrupted` | `SIGTERM`/`SIGINT` 정상 중단 · 사용자 정지 | **재개 대상** | **미반영 (`rerouted` / `interrupted`)** | **0 (비가산)** |

- **Phase A 저장 규약**: `error_snippet`은 **`redactSecrets()` 적용 → `cause=<enum>; ` 접두사 부착 → 300자 절단** 순으로 생성하며, `forks.metadata_json`에도 `{ cause: "<enum>" }` 구조 필드를 병행 저장한다.

### 3.2 비용 가중 동적 라우팅 수식 (기대 총비용 최소화)

1차 분석 §6 P1-2의 `EV = p / cost`는 ① 저신뢰·초저가 모델(예: `p=0.05, cost=0.001` → `EV=50`)을 고신뢰 모델(`p=0.95, cost=0.1` → `EV=9.5`)보다 선호하는 역전 현상, ② 구독형 정액 버킷(`cost=0` or `unknown`)에서 $0$ 나눗셈 발산 문제가 있다.

**올바른 수식 — 2단계 기대 완료비용 비교 ($\text{ETC}$ 모델)**:
태스크를 `sharp`(explore 직행)로 먼저 시도할 때 기대 비용은 성공 시 $C_{\text{sharp}}$로 끝나지만, 실패($1-p$) 시 결국 `split`(Lead + 재위임) 비용과 전환 오버헤드 $C_{\text{switch}}$를 추가 지불한다:

$$\mathbb{E}[\text{Cost}_{\text{sharp}}] = C_{\text{sharp}} + (1 - p) \cdot (C_{\text{split}} + C_{\text{switch}})$$

`sharp` 패스트패스가 `split` 직행보다 기대 비용이 낮을 필요충분조건 ($\mathbb{E}[\text{Cost}_{\text{sharp}}] \le C_{\text{split}}$):

$$p \ge \frac{C_{\text{sharp}} + C_{\text{switch}}}{C_{\text{split}} + C_{\text{switch}}}$$

여기에 구독 쿼터 희소도와 안전 하한/상한을 결합한 **동적 `sharp` 임계치 $\theta_{\text{sharp}}$** 를 정의한다:

$$C_{\text{eff}}(\text{slot}) = \begin{cases} \text{tierCost}(\text{slot}) \cdot \kappa_{\text{quota}}(\text{bucket}) & \text{(구독/버킷 프로필)} \\ \hat{c}_{\text{usd}}(\text{model}) \cdot \kappa_{\text{quota}}(\text{bucket}) & \text{(종량제 API 프로필, } \text{CostStatus} \neq \text{'unknown')} \end{cases}$$

$$\kappa_{\text{quota}}(b) = 1 + 4 \cdot \max\!\left(0,\; \frac{\text{turnsUsed}_b}{\text{budget}_b} - 0.5\right)^2 \quad (\text{예산 50\% 초과부터 2차 페널티 급등, 100\% 시 } 2.0\times)$$

$$\theta_{\text{sharp}} = \text{clamp}\!\left(\frac{C_{\text{eff}}(\text{explore}) + C_{\text{switch}}}{C_{\text{eff}}(\text{lead}) + C_{\text{switch}}},\; p_{\text{floor}}=0.70,\; p_{\text{ceil}}=0.90\right)$$

- **실측 시뮬레이션 (기존 59 테스트 호환 검증)**:
  - `quota-saver` (`explore = deepseek-v4.1-flash` 기준가 `1.0`, `lead = glm-5.3` 기준가 `5.0`, $C_{\text{switch}}=1.5$): $\frac{2.5}{6.5} = 0.385 \xrightarrow{\text{clamp}} \mathbf{0.70}$ (**기존 `SHARP_P_THRESHOLD = 0.70`과 완전 일치!**).
  - `claude-hybrid` ([roster.example.json:36-39](../.herdr/roster.example.json#L36-L39), 비싼 `explore`와 `lead`의 비용 격차가 작아짐: 예 `explore=3.5, lead=5.0`): $\frac{5.0}{6.5} = \mathbf{0.769}$ → 비싼 탐색 워커가 실패 확률이 조금만 높아져도 자동으로 `lead` 분할로 보수 전환.
  - **ROI 시너지 (추정 구조)**:
    1. `exit 0 ≠ 성공` + `stall` + `NOT_RETRYABLE`: 무의미한 `max_turns`/`stall` 재시도와 거짓 `p` 거품 차단 → 불필요한 워커 재스폰 및 오분기 감소.
    2. `config_error`/`interrupted` 격리: 정상 프로젝트 `p` 훼손 방지 → 멀쩡한 `explore_read` 태스크가 `split`(리드 승격, +4~6턴)으로 떨어지는 오승격 방지.
- **비용 메타데이터 인터페이스 (`roster.ts` 확장 — optional 필드)**:
  ```ts
  export type CostStatus = 'reported' | 'estimated' | 'unknown';
  export interface RolePricingSpec {
    currency?: 'USD' | 'CNY';
    inputPer1M?: number;
    outputPer1M?: number;
    cacheReadPer1M?: number;
    cacheWritePer1M?: number;
    /** 단가 미상 또는 정액 구독 시 상대 비용 가중치(기본: explore=1.0, lead=5.0) */
    relativeCost?: number;
  }
  ```
  `CostStatus === 'unknown'`이면 절대 `$0`으로 합산/표시하지 않고 `cost_status: 'unknown'`을 보존하며 라우팅 분모만 `relativeCost` 기본표를 사용한다(LoopForge `docs/token-pricing.md` 원칙 완벽 계승).

---

## 4. 보안(시크릿 리댁션 + Fail-Closed 구조화 Verdict) 정밀 설계

### 4.1 시크릿 방어 3중 경계 (Defense in Depth)

1. **Layer A — URL 쿼리 API 키 원천 제거 (`agentRunner.ts:486, 531`)**:
   - 현재 `agentRunner.ts:486` (`askNeonVerify`) 및 `531` (`runWithGeminiApi`)은:
     ```ts
     const url = `https://generativelanguage.googleapis.com/v1beta/models/${apiModel}:generateContent?key=${encodeURIComponent(apiKey)}`;
     ```
     형태로 시크릿을 URL에 넣고 있다. HTTP 오류 스택·프록시·`fetch` 예외 문자열에 URL이 직렬화되는 즉시 평문 키가 UI/DB로 유출된다.
   - **수정 계약**: URL에서 `?key=...`를 **완전 삭제**하고 HTTP 요청 헤더로 이동한다:
     ```ts
     const url = `https://generativelanguage.googleapis.com/v1beta/models/${apiModel}:generateContent`;
     headers: { 'Content-Type': 'application/json', 'x-goog-api-key': apiKey }
     ```
2. **Layer B — 자식 워커 환경변수 최소 격리 (`command_binding.go` 이식)**:
   - `agentRunner.ts:246,323,438` 및 `dg wrap`이 하위 워커(`pi`, `agy`, `devin`, `claude`)를 스폰할 때, 호스트 `process.env`의 무관한 타 공급자 자격증명(`OPENAI_API_KEY`, `ANTHROPIC_API_KEY`, `GH_TOKEN`, `GITHUB_TOKEN`, `AWS_SECRET_ACCESS_KEY`)이 읽기전용 `explore`/`verifier`에 무분별하게 상속되지 않도록 `buildSanitizedChildEnv(roleSpec)`가 명시 허용 목록(해당 `cli`/`provider`가 요구하는 키 + `PATH`, `HOME`, `GEMINI_TRICK_DB_PATH`, `HERDR_*`) 외 민감 키를 제거한다.
3. **Layer C — 전역 `src/decision/redact.ts` (패턴 + 런타임 env 값 이중 스크러빙)**:
   - **순수 함수, 무예외(Zero-Throw)**: `redactSecrets(input: string, extraValues?: readonly string[]): string`
   - **규칙 1 (런타임 실측 키 스크러빙)**: 시작 시 `process.env`에서 키 이름이 `/(_API_KEY|_TOKEN|_SECRET|_PASSWORD)$|^GEMINI_API_KEY$|^GOOGLE_API_KEY$/i`인 값 중 **길이 `>= 8`** 인 값을 수집하고(짧은 더미 값 오치환 방지), `raw` 및 `encodeURIComponent(raw)` 모두 `<redacted>`로 치환.
   - **규칙 2 (정규식 패턴 세트)**:
     - Env 할당: `\b([A-Z0-9_]*(?:API_KEY|TOKEN|SECRET|PASSWORD|PRIVATE_KEY))\s*[:=]\s*(['"]?)([^\s'"&;]+)\2` → `$1=$2<redacted>$2`
     - Auth 헤더/Bearer: `(\b(?:Authorization|x-goog-api-key|x-api-key)\s*[:=]\s*(?:Bearer\s+|Basic\s+)?)([^\s,'"]+)` / `\bBearer\s+[A-Za-z0-9._\-+/=]{8,}`
     - URL 쿼리 & userinfo: `([?&](?:key|api_key|apikey|token|access_token|secret|auth)=)([^&\s'"]+)` · `(https?:\/\/[^:@\/\s]+:)([^@\/\s]+)(@)`
     - 알려진 키 접두어: `AIza[0-9A-Za-z\-_]{20,}`, `sk-[A-Za-z0-9\-_]{16,}`, `gh[pousr]_[A-Za-z0-9]{20,}`, `AKIA[0-9A-Z]{16}`
   - **전수 적용 경계 (1차 분석 누락 지점 포함)**:
     - **최종 방어선 (`engine.ts`)**: `recordToolOutcome`, `closeFork`, `backpropFork`, `issueFork` DB 쓰기 직전 `errorSnippet`, `commandLine`, `metadata_json`에 강제 적용 (절단 **이전**에 리댁션!).
     - **상류 경계**: `agentRunner.ts` (`appendLog`, `latestAdvice`, `recordToolOutcomeSafe`), `agyStreamMapper.ts` (`errorSnippet` 414행 + **439/444행 `tool_info.output` 로그** + 521행), `transcriptMapper.ts` (209-216행), `dg-hook.ts` (305-310행), `dg.ts` (`--reason`, `--error`, `--title`, 스톨 tail 20줄).

### 4.2 Fail-Closed 구조화 Verdict + `dg backprop` 계약

1. **SSOT 경로 확정**: **`.herdr/verify/<fork_id>-verdict.json`**
   - 현행 Verifier 입력 브리프가 `.herdr/verify/<fork_id>-brief.md`([verifier.md:18](../.herdr/roles/verifier.md#L18), `scripts/herdr-quad-launch.ts:290` (pre-v2 launcher; current Rust equivalents: `crates/dgate-cli` `pipeline`/`dispatch` and `crates/dgate-core`))이므로 입·출력 계약을 같은 `.herdr/verify/`에 쌍으로 결속한다. (`.verify/`는 비정형 보고서/아카이브용으로 유지.)
2. **스키마 (`VerdictDocument` — LoopForge `GateResult` + `fork_id` / `target_head` 결합)**:
   ```json
   {
     "schema_version": 1,
     "fork_id": "fk_0123456789ab",
     "target_head": "e652494...",
     "decision": "pass | rework | fail | human",
     "reason": "판정 근거 (1~4000자, 필수)",
     "action_required": "human 또는 rework일 때 필수 조치 사항 (1~4000자)",
     "findings": [
       { "severity": "P0 | P1 | P2 | info", "title": "제목 (1~500자)", "evidence": "파일:행 또는 실행 출력" }
     ],
     "checked_commands": ["node --test tests/*.test.ts"],
     "artifacts": [".herdr/verify/fk_0123456789ab-brief.md"]
   }
   ```
3. **Fail-Closed 검증 불변식 (`src/decision/verdict.ts` `validateVerdictFile`)**:
   - **불변식 1 (파일·파싱)**: 파일 미존재, `> 64KB`, JSON 파싱 실패, `schema_version !== 1`, 알 수 없는 `decision` → **PASS 불가 (`valid: false, effectiveDecision: 'human'`)**.
   - **불변식 2 (Fork & HEAD 결속)**: `verdict.fork_id !== expectedForkId` → 거부(Replay 차단). 옵션으로 `expectedHead`가 주어지면 `verdict.target_head === expectedHead` 불일치 시 **Stale Verdict 거부(`human`)**.
   - **불변식 3 (모순 판정 차단)**:
     - `decision === 'pass'` 이면서 `findings`에 `severity === 'P0' || severity === 'P1'` 이 1건이라도 존재하면 **거부 → `human`** (1차 분석의 `severity<=P1` PASS 허용 오류 교정).
     - `decision === 'fail' || decision === 'rework'` 인데 `findings.length === 0`이거나 `evidence`가 비공백 문자열인 항목이 0건이면 **거부 → `human`** (근거 없는 FAIL 차단).
     - `decision === 'human'` 인데 `action_required`가 비어 있으면 **거부**.
4. **`dg backprop` / `dg close` 연동 규약**:
   - `dg backprop --fork <id> --verdict-file <path> [--expected-head <sha>] [--max-reworks 2]`:
     - 검증 실패 또는 `decision === 'human'` → **트랜잭션 내 `waiting_human: true` 마킹 (EWMA `ok=0` 미반영)** + stdout JSON `action: 'escalate_human'`, **exit 3** (또는 명확한 non-PASS status JSON, 절대 PASS 아님!).
     - `decision === 'pass'` → `closeFork(db, forkId, 'ok', 'verifier', reason)` (이미 `ok`면 idempotent).
     - `decision === 'fail'` → `backpropFork(db, forkId, penalty=2.0, reason)` (`status='backprop_fail'`, `source='neon_backprop'`, `cause=gate_fail`).
     - `decision === 'rework'` → `forks.metadata_json.rework_count` 조회:
       - `rework_count < maxReworks`: `rework_count += 1`, `backpropFork(..., penalty=1.0)` 또는 재작업 루프 진입.
       - `rework_count >= maxReworks`: LoopForge `node_outcome.go:75-82`와 동일하게 **`waiting_human` 파킹** (인프라 상한 소진을 일반 `fail`로 덮어쓰지 않음).
   - **1회 세션 복구 (LoopForge `gate_submit.go` 패턴)**: Verifier가 마크다운만 남기고 `-verdict.json`을 누락한 경우 리드/디스패처가 1회 `"verdict JSON만 기록하라"` 재요구 후, 여전히 누락이면 `human` 파킹.
   - **`dg retro --fork <id>` (opt-in 분리)**: `dg close --outcome fail` 시 자동 파일 생성을 피하고(테스트·외부 repo 워킹트리 오염 방지), 필요 시 `dg retro --fork <id> --out .herdr/retro/<fork_id>.md`가 DB에서 시도 횟수, `cause`, 최근 실패 도구 상위 5건, 다음 시도 권고를 마크다운으로 추출해 다음 워커 브리프에 주입한다.

---

## 5. 실행 가능한 차기 마일스톤 로드맵 (Phase A / Phase B)

> **공통 불변 조건**: ① 외부 npm 패키지 **0개** (Node v24 + `node:sqlite` 내장 모듈만 사용), ② `tsconfig.json` **`erasableSyntaxOnly: true`** 준수 (`enum`·파라미터 프로퍼티 금지, `as const`+`type`만 사용), ③ **기존 59개 테스트 전건 무수정 통과**.

### 5.1 Phase A — DDL 무변경 · 최고 ROI 최소 구현 묶음 (3개 독립 PR)

#### PR-A1: 시크릿 방어 3중 경계 + `agentRunner` REST/Agy 타임아웃 (예상 ~160줄)
- **신규 파일**: `src/decision/redact.ts` (`redactSecrets`, `buildSanitizedChildEnv`)
- **수정 파일**:
  - `src/backend/agentRunner.ts`: `486,531`행 `?key=` → `x-goog-api-key` 헤더 전환; `runWithAgy` 스톨 타이머(`STALL_MS` 기본 180s — thinking 여유) & `runWithGeminiApi` `AbortSignal.timeout(60_000)` 추가; 모든 `appendLog`/`latestAdvice`/`recordToolOutcomeSafe` 경로에 `redactSecrets` 적용.
  - `src/decision/engine.ts`: `recordToolOutcome`, `closeFork`, `backpropFork`, `issueFork` DB 입력부 `redactSecrets` 적용.
  - `src/backend/agyStreamMapper.ts` (`414,439,444,521`), `src/backend/transcriptMapper.ts` (`209-216,251`), `.agents/hooks/dg-hook.ts` (`305-310`): `redactSecrets` 적용.
- **DDL 변경**: **없음 (0건)**.
- **신규/회귀 테스트 불변식**:
  - 기존 59/59 PASS + 단위 테스트 5건 (`?key=` URL 부재 및 `x-goog-api-key` 헤더 검증, env 시크릿 마스킹 + `<8자` 오치환 방지, URL userinfo/Bearer 마스킹, `agyStreamMapper` output 로그 마스킹, `redactSecrets` 무예외).

#### PR-A2: 원자적 Fencing + `dg wrap` 워치독/하트비트/산출물 계약 + 실패 원인 분류 (예상 ~260줄)
- **수정 파일**:
  - `src/decision/engine.ts`:
    - `settleOrphans`, `closeFork`, `backpropFork` TOCTOU 수정 (`BEGIN IMMEDIATE` 내 재조회 + `changes === 1` 가드 + `nowMs` 미지정 시 DB 시계 옵션).
    - `commitWrapOutcome` 신규 단일 트랜잭션 (`gen`/`attempt` 펜싱 + `dedupe_key` + `record`·`close` 원자화).
    - `FailureCause` 11종 타입 및 `classifyFailure()` + `error_snippet` `cause=<enum>; ` 접두 규약 + `config_error`/`interrupted`의 `stats_summary`·`consecutive_errors` 격리 + `ttl_orphan` `weight = 1.0` 엄격 유지.
  - `src/decision/dg.ts`:
    - `cmdWrap`: `spawn(..., { stdio: ['inherit','pipe','pipe'], detached: true })` 전환 + 20줄 리댁션 tail 링버퍼 + `STALL_MS`/`MAX_TURN_MS` 그룹 kill + **진전 연동 `touchFork` 하트비트**.
    - opt-in CLI 플래그: `--require-artifact`, `--require-nonempty`, `--require-stdout-nonempty`, `--stall-ms`, `--max-ms`, `--expected-gen`, `--expected-attempt`, `--claim-attempt`. (플래그 미지정 시 기존 테스트 12 동작 100% 호환!)
  - `scripts/dispatch.ts`:
    - `sharp` explore 커맨드에 `--require-stdout-nonempty --stall-ms 120000` 주입 (기존 `tests/ipc-cli-launcher.test.ts` 테스트 4 assert 문자열 100% 유지).
    - `acquireScopeLease` 기반 동일 `repo_dir`/`worktree` 중복 점유 체크(dry-run 제외).
- **DDL 변경**: **없음 (0건)** (`forks.metadata_json`·`decision_events.error_snippet`/`dedupe_key` 활용).
- **신규/회귀 테스트 불변식**:
  - 기존 59/59 PASS + 통합 테스트 6건 (① exit0 + 무산출물 → `ok=0, cause=artifact_missing`, ② exit0 + `rerouted` → `status=rerouted` + 표본 0건, ③ 동시 `settleOrphans` 경합 시 `ttl_orphan` 정확히 1건, ④ 조기 `abandoned` 후 지연 `dg wrap` 종료 시 펜싱 차단으로 이중 표본 0건, ⑤ 무출력 스톨 강제 종료 + `cause=stall` + 하트비트 정지 확인, ⑥ `config_error` 시 EWMA/`__GLOBAL__` 미오염).

#### PR-A3: Fail-Closed 구조화 Verdict + `dg retro` + 역할 계약서 갱신 (예상 ~180줄)
- **신규 파일**: `src/decision/verdict.ts` (`VerdictDocument`, `validateVerdictFile`, git `HEAD` 비교)
- **수정 파일**:
  - `src/decision/dg.ts`: `dg backprop --verdict-file <path> [--expected-head <sha>] [--max-reworks 2]`, `dg retro --fork <id> [--out <path>]`.
  - `.herdr/roles/verifier.md`, `.herdr/roles/lead.md`: `.herdr/verify/<fork_id>-verdict.json` 생성 계약, 1회 재요구, fail-closed `human` 파킹 지침 반영.
- **DDL 변경**: **없음 (0건)**.
- **신규/회귀 테스트 불변식**:
  - 기존 59/59 PASS + 통합 테스트 4건 (`pass`+P1 finding 거부 → `human`, 파싱 실패/누락 → `human` fail-closed, `target_head` 불일치 거부, `dg retro` 마크다운 생성 및 `cause`/실패 상위 요약 검증).

---

### 5.2 Phase B — 스키마 진화(`PRAGMA user_version`) & 비용·타이밍·체크포인트 계층

Phase A 실측 로그(2주간 `cause` 분포·`backprop` 발동률·스톨 빈도) 확보 후 착수한다:

| 항목 | 설계 내용 | 선행 조건 / 의존 |
| :--- | :--- | :--- |
| **B1. DDL v2 마이그레이션** | `PRAGMA user_version = 2` 기반 무중단 마이그레이션: ① `forks`에 `generation`, `attempt`, `lease_owner`, `lease_expires_ms` 및 `status IN (...,'interrupted','waiting_human')` 정식 승격, ② `decision_events`에 `cause`, `input_tokens`, `output_tokens`, `cache_read_tokens`, `cache_write_tokens`, `cost_usd`, `cost_status` 컬럼 추가, ③ `fork_intervals(fork_id, attempt, phase, started_at_ms, ended_at_ms)` 신설. | Phase A 완료 & 실측 |
| **B2. 비용-인식 동적 라우팅** | `roster.ts` `RolePricingSpec` + `token_pricing.go` 단가표 결합 → §3.2의 $\theta_{\text{sharp}}$ 동적 계산 + `agy_budget` 50% 초과 시 쿼터 희소도 승수 $\kappa_{\text{quota}}$ 반영 (`CostStatus='unknown'` 0원 은폐 금지). | B1 |
| **B3. 실행/대기 시간 분리** | `fork_intervals` 구간 합집합 기반 `dg stats --timing` (`ExecutionMs`, `WaitingMs`, `WallMs`, 병렬 중복 제거 — `run_timing.go` 정합 구현). | B1 |
| **B4. Git-Native 체크포인트** | `.herdr/checkpoints/<run>/`에 `git diff HEAD` + untracked 패치 저장/검증 후 `git worktree remove` 회수(`MAX_CONCURRENT_CODING=2` 슬롯 탄력 운용; 저장 실패 시 worktree 삭제 거부 불변식 계승). | 독립 |
| **B5. `dg report` 규칙 후보** | `runeval/facts.go` 기반 도구 반복/핑퐁/오류 상위 12 집계 → ICM·LESSONS **후보 diff만 출력** (자동 적용 `apply.go` 영구 Skip). | B1 |
