<!-- dgate:begin v=2026-11-24 — dg setup가 관리하는 블록. 직접 수정 말 것, 갱신은 `dg setup`. -->
## dgate 오케스트레이션 계약 (요약)

- **자동 병렬 기본값**: 겹치지 않는 독립 작업이 2개 이상이면 명시 요청 없이 격리 `git worktree` + 병렬 워커(`dg dispatch` + `dg wrap`/`dg pipeline run`)를 기본 동시 기동한다(직렬은 동일 파일 충돌·`--after` 의존만 예외). 착수 전 `dg suggest-sublead --scopes <p1,p2,...>`로 비겹침 그룹 수와 추천 병렬 배치를 확인.
- **리드 역할 분리·탐색 위임**: 리드는 계획·판단·배차·통합만 수행한다. **파일 3개 이상 탐색·코드 구조 파악·CI 실패 로그 분석·브리프 초안 조사**는 리드가 직접 `read_file`/`rg`/`gh run view`를 반복하지 말고 `dg explore "<조사 범위>"`(병렬 시 `--bg`)로 로스터의 저비용 읽기전용 `explore` 워커에 위임한다. **단순 수정·검증 P2/P3 소수 보완**도 리드가 직접 편집하지 말고 하위 코더에 위임한다(1~2개 파일 단순 확인만 리드 직접 허용).
- **워커 실행**: `dg wrap --label <역할>-<주제> --fork <게이트발급>` 후 `hc run --bg`로 띄운다. `nohup`/`disown` 분리 금지, wrap 없는 직접 CLI 실행 금지(stall 감시·텔레메트리 누락).
- **배차**: strict dispatch 모드에서 delegate_swarm wrap은 `dg dispatch`/`dg route`가 발급한 `--fork`로만 실행된다(게이트 자동 판정 경유).
- **대기·보고**: 워커 대기는 `hc wait`(sleep·폴링 금지), 완료 보고는 `dg send $HC_TERMINAL_ID <내용>`(전달 확인·재전송 내장, 미확인 exit 1).
- **정리**: 끝난 워커 터미널은 즉시 `hc kill; hc rm` (또는 `dg reap` 일괄 정리).
- **자문 3관문**: ① 계획 확정 전(g1) ② 같은 오류 2회째(g2) ③ 최종 머지 전(g3) — `dg wrap --label advisor-g<N>-<주제>`로 자문 세션, 판정 마커 `[advisor:pass]` / `[advisor:challenge:<이유>]`, pass는 `.herdr/verify/advisor-pass*` 파일로 기록, 판정 후 즉시 정리. g3 pass 없이 머지 금지(리드 세션 생성 시 `HERDR_MERGE_GATE=1`이면 물리 차단).
- **자원 상한**: worktree는 저장소별 상한(기본 5, `.herdr/limits.json` `maxWorktrees`)까지만 만든다 — `dg hook --guard`가 초과 `git worktree add`를 거부하고 `dg dispatch`가 `[block]`으로 알린다. 상한에 걸리면 기존 worktree를 `dg worktree remove`로 정리하거나 순차 진행한다.
- **wrap 없이 워커를 띄울 때**: `hc run … --label dg.fork=<fork_id>`를 붙인다. 종료 뒤 `dg reconcile`(또는 `dg settle-orphans`)이 터미널 exit 코드로 fork를 닫아 TTL 고아(`abandoned`)가 되지 않는다.
- **검증 역귀속**: 독립 검증 판정은 `.herdr/verify/<fork_id>-verdict.json` + `dg backprop --verdict-file`로 원본 fork에 반영.
- **검증 pi 워커 격리**: `pi --no-session` 워커는 `PI_CODING_AGENT_DIR=~/.pi/agent-verify` 환경으로 실행(세션 의존 확장 충돌 회피).
- 전체 계약·설명: dgate 저장소 `skills/dgate/SKILL.md`.

- **TODO 위치 등록 · 배차 전 TODO 게이트**: `TODO.md` · `.sdd/`(`sdd-tool` 최초 진행 태스크) · `.todo-flow/`(`todo-flow` 후속 트랙)는 자동 감지된다. 그 외 위치에 체크박스 TODO 파일을 만들면 PostToolUse 훅(`dg hook --collect`)이 `.herdr/todo-path`에 자동 등록하며, 수동 등록·변경은 `dg todo-location --repo <루트> -- "<위치규칙>"`으로 한다(반드시 `--` 뒤). 이미 등록된 저장소는 규칙을 덮어쓰지 말고 그 위치에 만든다. TODO 미등록 저장소에 `dg dispatch` 또는 자동 깨우기가 돌면 워커 투입을 거부하지 않고 `[dgate TODO 작성 요청]`을 주입·전송하므로 작업 전 TODO 항목을 먼저 등록한다.

<!-- dgate:end -->
