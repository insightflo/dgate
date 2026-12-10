# LoopForge 참조 — `Tencent/LoopForge` × dgate (2026-12-01 정리)

> [Docs Hub](./README.md)
>
> **Status: Reference — Current**

dgate(전신 `decision-orchestrator`)의 실행 가드레일·체크포인트·텔레메트리 설계는 **Tencent/LoopForge**(Go, `internal/engine/*`, `internal/procwatch`)를 원문 교차 검증해 흡수했다. 원 분석서 두 편을 전신 저장소에서 옮겨 왔다(경로만 치환).

| 문서 | 내용 |
|---|---|
| `loopforge-analysis.md` | 1차 분석 — 엔진 구조·노드 결과·병렬 실행·procwatch·gate_submit·토큰 가격 |
| `loopforge-arch-hydrogen.md` | 통합 설계안 — §2 상태전이·동시성(Fencing·Keyed Lock·Heartbeat), §3 표본 정직성·비용/턴 ROI, §4 시크릿 댁션·Fail-Closed 구조화 Verdict, §5 로드맵 |

## dgate에 계승된 것
- **체크포인트 불변식** — `dg checkpoint create/verify/restore`: `git diff HEAD` + untracked 아카이브 + `manifest.json`(sha256). **저장·해시 검증 성공 전에는 `dg worktree remove`를 절대 거부**, 복원은 신규 worktree에 무손실 재적용.
- **구조화 Verdict** — `crates/dgate-core/src/verdict.rs`(verdict.ts 포팅, arch §4.2·§5.1): `.herdr/verify/<fork>-verdict.json` → `dg backprop --verdict-file`, 시크릿 댁션(`redact.rs`).
- **실행 가드레일** — `dg wrap`(stall/max/heartbeat, require-artifact), `dg hook --guard`, procwatch 격인 OS 프로세스 감시(live_sync).
- **텔레메트리·ROI** — `dg record/stats/report`, `--cost/--timing`, θ_sharp 동적 임계(기대 총비용 최소화).

## 설계안은 있었지만 아직 dgate에 없는 것 (부채)
- **Fencing·Keyed Lock**: 동일 키(저장소·경로) 워커의 중복 실행 방지 — 지금은 `dg suggest-sublead --scopes`로 사전 분해만.
- **Heartbeat 기반 실행/대기 분리 타이밍**: `forks`에 `last_touch_ms` 단일 타임스탬프만(arch §1 결함 4) — 구간 이벤트 미도입.
- **자동 채택 루프**(RRSI): 비용·잡음 규칙 실측 전이라 미도입(아래 `harness-evolution-references.md`).
