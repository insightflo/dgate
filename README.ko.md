<p align="right">
  <a href="README.md">English</a> · <strong>한국어</strong>
</p>

<p align="center">
  <img src="./assets/readme/hero-ko.png" width="100%" alt="dgate — 실측 통계 기반 멀티 에이전트 오케스트레이터 (리드 0턴 sharp 직행 · 0토큰 Sublead 파이프라인)">
</p>

<div align="center">

<p>
  <img src="https://img.shields.io/badge/dependencies-0_npm-2ea043?style=flat-square" alt="npm 의존성 0개">
  <a href="#rust-v2-워크스페이스--선택적-gpui-관제앱"><img src="https://img.shields.io/badge/Rust_v2_+_GPUI-~3.7ms_startup-dea584?style=flat-square" alt="Rust v2 ~3.7ms 기동"></a>
  <img src="https://img.shields.io/badge/platform-macOS%20%7C%20Linux%20%7C%20Windows-0078d4?style=flat-square" alt="macOS Linux Windows">
  <a href="#테스트-검증"><img src="https://img.shields.io/badge/tests-576_total-2ea043?style=flat-square" alt="576건 테스트"></a>
  <img src="https://img.shields.io/badge/node-%3E%3D22.6-339933?style=flat-square" alt="Node 22.6+">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-111827?style=flat-square" alt="MIT License"></a>
</p>

<p>
  <a href="#라이브-관제-화면-실화면">라이브 관제</a> ·
  <a href="#사용-전제조건-herdr--hc-필요-범위">전제조건</a> ·
  <a href="#30초-quick-start">Quick Start</a> ·
  <a href="#아키텍처">아키텍처</a> ·
  <a href="#0토큰-sublead-파이프라인--cli">0토큰 파이프라인 &amp; CLI</a> ·
  <a href="#모델구독-가변-설정-rosterjson">Roster 설정</a> ·
  <a href="#보안격리-설계">보안·격리</a> ·
  <a href="#rust-v2-워크스페이스--선택적-gpui-관제앱">Rust v2 &amp; GPUI</a>
</p>

로컬 CLI 에이전트(`claude` · `codex` · `devin` · `pi` · `gemini` · `agy` · `custom`)를 5개 역할 슬롯(`lead` · `explore` · `coder` · `verifier` · `advisor`)에 자유 바인딩하고, SQLite 실측 통계가 안정된 태스크는 읽기전용 워커로 직행시켜 **리드 LLM 턴을 0으로** 만든다. 웨이브 내부 전이는 **0토큰 상태머신**이 격리 `git worktree`로 구동하며, 구독·쿼터가 바뀌면 `roster.json` 하나만 교체한다.

<!-- gitreels:start -->
<p align="center">
  <a href="https://gitreels.com/insightflo/dgate"><img src="https://gitreels.com/insightflo/dgate.webp" alt="insightflo/dgate in 15 seconds" width="100%"></a>
  <br>
  <a href="https://gitreels.com"><img src="https://gitreels.com/badge.svg" alt="Made with GitReels" height="24"></a>
</p>
<!-- gitreels:end -->

</div>

---

## 라이브 관제 화면 (실화면)

`dgate`는 단일 로컬 SQLite SSOT(`~/.local/state/dgate/decision.db`)를 공유하는 3종의 네이티브 관제 표면을 제공합니다: **듀얼 뷰 localhost SSE 웹 대시보드**(`dg serve` — 영속화되는 KLIC Dark/Light 테마 토글, 헤더 Decision Gate ON/OFF 스위치, Decision API 설정 모달 내장), **Rust ratatui TUI**(`dgate-tui`), **선택적 GPUI 데스크톱 앱**(`dgate-gui`). 아래 캡처는 모두 실제 UI에서 민감 경로를 제거해 촬영한 실화면입니다.

### 1. 시그널 토폴로지 (Dark 모드) — `dg serve`

Lead · Sublead 클러스터(`↳ sublead-*`) · 병렬 워크트리 코더 · 읽기전용 탐색기 · 독립 검증자 · 온디맨드 자문의 실시간 연결 그래프와 EWMA Beta Decision Gate 바(`θ_sharp = 0.70`), 왼쪽 저장소별 마크다운 할 일(TODO) 패널, 오른쪽 인스펙터 + 리드 콘솔을 한 화면에 통합합니다.

<p align="center">
  <img src="./assets/readme/screen-topology-dark.png" width="100%" alt="dg serve 다크 시그널 토폴로지 실화면 — TODO 패널, Decision Gate 확률 바, 활성 워커 4개, 로컬 상태 인스펙터 및 리드 콘솔">
</p>

### 2. 팩토리 파이프라인 뷰 (Light 모드) — `dg serve`

상단 토글 한 번으로 **팩토리(Light)** 모드로 전환하면 `로컬 트리거 → 5단계 파이프라인(Dispatch · Coder · Verifier · Advisor · Backprop) → 로컬 결과`가 한눈에 펼쳐지며, 활성 단계만 밝게 강조되고 오른쪽에서 OS·herdr 실시간 매핑 프로세스를 확인합니다.

<p align="center">
  <img src="./assets/readme/screen-factory-light.png" width="100%" alt="dg serve 라이트 팩토리 파이프라인 뷰 실화면 — 5단계 파이프라인, 활성 코더·검증자 카운터, 할 일 목록 및 실시간 매핑 프로세스">
</p>

### 3. 인스펙터 상세 화면 — 리드 콘솔 & 파일시스템 발자국

- **라우팅 상세 · 감사 로그 & 리드 콘솔**: 선택한 노드의 사후확률·메타데이터·`decision_events` 감사 로그를 보면서, 하단 리드 콘솔에서 `hc read`/`hc send` · 파일·이미지 첨부 · 슬래시 명령 · 단축 지시 칩으로 리드를 직접 지휘합니다.

<p align="center">
  <img src="./assets/readme/screen-detail-console.png" width="100%" alt="dg serve 상세·로그 인스펙터와 확장된 리드 콘솔 실화면 — 역할별 색 구분 출력과 검증 판정 요약">
</p>

- **파일시스템 발자국 & 워커 범위 감사 (`발자국` / `dg footprint scan`)**: 호스트 Disk/RAM 게이지, 최근 15분 용량 증감·새 파일·DB 누적 수와 함께, 지정된 `scope` 밖 파일을 건드린 워커(`밖 1`)를 즉시 경고합니다.

<p align="center">
  <img src="./assets/readme/screen-detail-footprint.png" width="100%" alt="dg serve 파일시스템 발자국 인스펙터 실화면 — 디스크·RAM 게이지, 15분 증감, DB 수 및 워커 범위 밖 변경 경고">
</p>

### 4. 네이티브 Rust 터미널 대시보드 — `dgate-tui`

외부 의존성 없이 `~3.7ms` 만에 기동하는 ratatui TUI. `roster.json` 핫리로드, Decision Gate `θ_sharp` 임계선 마커, Sublead 클러스터 귀속, 가로 오버플로 팬(`←`/`→`) 및 읽기전용 라이브 텔레메트리를 제공합니다.

<p align="center">
  <img src="./assets/readme/screen-tui.png" width="100%" alt="dgate-tui 네이티브 Rust ratatui 터미널 대시보드 실화면 — Advisor, Lead, Verifier, Decision Gate 바, 워커 4종 및 decision_events 로그">
</p>

<details>
<summary><b>관제 명령어 &amp; TUI 단축키</b></summary>

```bash
dgate-tui                                        # 네이티브 ratatui TUI (현재 레포 · 전체는 --all)
dgate-tui --demo                                 # 내장 데모 스냅숏 렌더 (DB·hc 불필요)
dgate-tui --snapshot                             # 현재 상태 정적 프레임 stdout 출력
dg serve --port 4747 --scope-tabs 0              # localhost SSE 웹 대시보드 (KLIC Dark/Light 테마 · 토폴로지/팩토리 뷰 · 설정 모달)
dg serve --port 4747 --auto-wake                 # 하위 에이전트가 0개일 때 TODO 미등록(60s)·리드 유휴(TODO≥1, 60s)·리드 단독 작업(TODO≥2, 180s) 자동 요청/깨우기
dg explore "인증 미들웨어와 관련 테스트 구조 조사"  # 저비용 읽기전용 explore 워커 1줄 위임 (--bg로 병렬 hc run)
dg serve --port 4747 --public-origin https://dg.example.com \
  --cf-access-team my-team --cf-access-aud <aud> --cf-access-email <allowed-email>  # 역방향 프록시 + Cloudflare Access RS256 JWT 이중 검증
dg footprint scan                                # 파일시스템 발자국 + 워커 범위 감사 (dg footprint show)
dg todo-location --repo <dir> -- "docs/roadmap.md"  # 프로젝트 TODO 위치 등록 → 웹 할 일 패널 연동 (비표준 *todo*/*tasks*.md는 PostToolUse에서도 자동 등록)
npm run ui-gate                                  # 헤드리스 Chromium UI·대비·접근성·보안 자동 검증 (16개 항목)
npm run dgate-gui                                # 선택적 GPUI 0.2.2 GPU 가속 데스크톱 관제앱
```

| 단축키 | 동작 |
| :--- | :--- |
| `q` / `Q` / `ㅂ` / `Ctrl+C` | 종료 |
| `a` / `A` | 전체 레포 / 현재 레포 스코프 토글 |
| `r` / `R` | 즉시 새로고침 |
| `←` / `→` | 선택 워커 카드 좌우 이동 (가로 오버플로 팬) |
| `Tab` / `Shift+Tab` | 포커스 / 뷰 탭 앞뒤 순환 |
| `1`–`4` | 컴팩트 뷰 탭 1–4 직접 이동 |

</details>

---

## 핵심 장점

- **실측 통계 기반 Decision Gate (리드 0턴 직행)** — SQLite(WAL) 위 EWMA Beta 사후확률로 안정된 저위험 태스크는 `sharp`(읽기전용 워커 직행, 리드 0턴)으로, 쓰기·고위험·연속 오류 2회는 `split`(리드 승격)으로 자동 분기합니다.
- **0토큰 Sublead 파이프라인 & 경량 사전 탐색** — 비겹침 독립 태스크가 2개 이상이면 기본값으로 격리 `git worktree` 병렬 실행합니다. `file:line` 앵커가 없으면 읽기전용 `explore` 워커가 `.herdr/context/<fork_id>-map.md`를 선행 생성하고, 웨이브 전이(`explore → coder → verifier → rework/g3 → READY_PR`)는 상주 LLM 없이 `dg pipeline run`(0토큰 상태머신)이 구동합니다.
- **이종 모델 교차검증 & 물리적 가드레일** — Fail-Closed 읽기전용 훅(`dg hook --guard`), 워크트리 상한·쓰기 허용 경로(`.herdr/limits.json`), 삭제 전 SHA-256 체크포인트 물리 게이트(`exit 4`), 구조화 판정 역전파(`dg backprop`)를 기본 내장합니다.
- **단일 Rust v2 워크스페이스 & npm 의존성 0개** — macOS · Linux · Windows 3-OS 네이티브 지원(`~3.7ms` 기동, GitHub Actions 3-OS CI 검증). `npm run install:global` 한 번으로 어느 저장소에서든 `dg` · `dgate` · `dgate-tui` · `dgate-gui`를 즉시 실행합니다.

---

## 사용 전제조건 (`herdr` / `hc` 필요 범위)

`dgate`는 **로컬 판정·관측 계층**과 **백그라운드 워커 세션 제어 계층**이 분리돼 있습니다. 도입 단계별 전제조건은 아래와 같습니다.

| 구성 요소 | 필요 여부 | 활성화되는 기능 |
| :--- | :--- | :--- |
| **Rust toolchain (`cargo` stable)** + **`git`** | **필수** | 전체 바이너리(`dg` · `dgate` · `dgate-tui` · `dgate-gui`) 빌드, 격리 `git worktree` 및 SHA-256 체크포인트. |
| **로컬 코딩 CLI (1종+)** (`claude` · `codex` · `devin` · `pi` · `gemini` · `agy` · `custom`) | **AI 실행 시 필수** | 실제 역할 슬롯(`lead` · `explore` · `coder` · `verifier` · `advisor`) 실행. 미설치 시에도 `--dry-run` · `dg route` · `dg stats` · `--demo`는 단독 실행 가능. |
| **`herdr` (`hc` CLI / `herdr-app`)** | **풀 오케스트레이션·리드 콘솔 필수** | 백그라운드 병렬 워커 기동·제어(`hc run --bg -- dg wrap ...`), `dg pipeline run`, `dg send` · `dg reconcile` · `dg reap`, Sublead 클러스터 귀속, `dg serve` **리드 콘솔**(`hc read`/`hc send`/`hc put` 첨부·알림 배지). |
| **Node.js 22.6+** | **선택** | `npm run` 편의 스크립트 및 `npm run install:global` 전역 래퍼 설치(외부 npm 의존성 0개). |
| **`fswatch`** / **`GEMINI_DECISION_API_KEY`** | **선택** | `fswatch`는 `dg footprint` 실시간 감시 보강, API 키는 선택적 `shadow`/`on` 확률 보정용(기본 `DECISION_API=off`, 완전 무료 로컬 SQLite 통계). |

> [!IMPORTANT]
> **`herdr` (`hc`) 없이도 쓸 수 있나요?**  
> - **단독 모니터링·라우팅·래핑은 `hc` 없이 100% 동작합니다**: `dg route` · `dg gate` · `dg wrap` · `dg stats` · `dg report` · `dg checkpoint` · `dg hook --guard` · `dgate-tui` · `dg serve`(OS `ps` 프로세스 감지, 로컬 git/워크트리, TODO 패널, 파일시스템 발자국)는 외부 런처 없이 단독 실행됩니다.  
> - **자동 병렬 워커 배차와 웹 리드 콘솔에는 `hc` (`herdr`)가 필요합니다**: 백그라운드 워커 자동 스폰(`dg dispatch` 실기동 · `dg pipeline run`)과 대시보드에서 리드에게 직접 지시(`hc send`)하려면 `PATH`(또는 `HC_BIN`)에 `hc`가 설치돼 있어야 합니다. 현재 환경 충족 여부는 `npm run setup:check`로 즉시 확인할 수 있습니다.

---

## 30초 Quick Start

Node.js는 **선택 사항**입니다. 실제 제품은 Rust 워크스페이스이며, 실행 방식에 맞는 경로를 고르면 됩니다.

### 경로 A: 순수 Rust (Node.js 0개)

```bash
git clone https://github.com/insightflo/dgate.git && cd dgate
cargo build --release --workspace       # dg · dgate · dgate-tui · dgate-gui 빌드
./target/release/dg setup --check       # 읽기전용 환경 진단
./target/release/dg serve --port 4747   # 웹 대시보드 — 또는 ./target/release/dgate-tui 실행
```

`cargo build --release`만 실행하면 기본 워크스페이스 멤버(`dgate-core` + `dg`/`dgate` CLI)만 빌드됩니다. TUI·GUI 바이너리까지 필요하면 `--workspace`를 붙여야 합니다.

### 경로 B: 전역 래퍼 (Node.js >= 22.6)

```bash
git clone https://github.com/insightflo/dgate.git && cd dgate
npm run build            # cargo build --release --workspace
npm run install:global   # ~/.local/bin에 dg · dgate · dgate-tui · dgate-gui 래퍼 설치
dg setup --check         # Rust · 코딩 CLI · hc(herdr) · roster 읽기전용 진단
dg serve --port 4747     # localhost SSE 웹 대시보드 시작 — 또는 dgate-tui / dgate-gui
```

> [!WARNING]
> `~/.local/bin/*` 래퍼는 **이 클론 경로에 묶여 있습니다**. 바이너리를 복사하는 것이 아니라 저장소 안의 `target/release` 또는 `target/debug`를 실행합니다. `git pull` 또는 `cargo clean` 뒤에는 `npm run build`를 다시 실행하고, 저장소를 이동하면 `npm run install:global`도 다시 실행하세요.

> [!TIP]
> **무침습 3모듈 독립 도입**: 필요한 모듈만 골라 쓸 수 있습니다. 모듈 1–2는 대상 저장소 파일을 **0개** 수정합니다:
> 1. **모니터 단독** (`dgate-tui` · `dg serve` · `dgate-gui`) — 레포 파일 수정 0건, `hc` 없이도 OS `ps` + SQLite 관측 가능.
> 2. **라우터 단독** (`dg route` · `dg stats` · `dg suggest-session`) — 순수 로컬 SQLite 텔레메트리, `hc` 불필요.
> 3. **풀 오케스트레이터** (`dg dispatch` · `dg pipeline` · `dg merge-train`) — `hc` + 1종 이상의 코딩 CLI 필요.
>
> 레포 가드 설치는 명시적 opt-in입니다. `dg setup --repo <dir>`를 실행해야만 `.agents/hooks.json`과 `AGENTS.md` 관리 계약 블록(및 로컬 git exclude 메타데이터)을 설치·갱신합니다. Monitor-only 또는 Router-only 사용에는 절대 필요하지 않습니다.

<details>
<summary><b>단독 3줄 리허설 (<code>hc</code>·외부 CLI·API 키 없이 바로 실행)</b></summary>

```bash
./target/release/dg route --task-kind explore_read                                  # sharp/split 라우팅 판정 (LLM 0턴)
./target/release/dg wrap --route tool_select --tool-class shell_exec -- echo hi     # 명령 워치독 래핑 + 텔레메트리
./target/release/dg stats --cost --timing && ./target/release/dg report             # 비용·타이밍 통계 및 규칙 후보 리포트
./target/release/dg dispatch --task-kind multi_edit --repo . --dry-run              # 안전한 계획 리허설 (:memory: DB)
```

- **에이전트 스킬 연동**: [skills/dgate/SKILL.md](skills/dgate/SKILL.md)

</details>

---

## 아키텍처

<p align="center">
  <img src="./assets/readme/architecture-ko.svg" width="100%" alt="dgate Pre-Lead Decision Gate (Layer 0) 및 5계층 오케스트레이션 아키텍처">
</p>

| 계층 | 역할 | 핵심 계약 |
| :--- | :--- | :--- |
| **Layer 0 · Pre-Lead Router** | `dg route` / `dg dispatch` (LLM 0턴) | 태스크 7종(`explore_read` · `code_search` · `single_edit` 등) EWMA Beta 사후확률로 `sharp`/`split` 분기 |
| **Layer 1 · Lead** | 계획 수립 · 브리프 발행 · 직렬 머지 | `HERDR_DB_WRITE=1` 통계 기록, `merge_danger` · `--after` 게이트 유지 |
| **Layer 2 · Swarm / Pipeline** | 읽기전용 탐색 + worktree 병렬 코딩 | 비겹침 영역 기본 병렬, 웨이브 내부 전이는 `dg pipeline run`(0토큰) |
| **Layer 3 · 독립 검증자** | 이종 모델 · 읽기전용 교차 검증 | `.herdr/verify/<fork_id>-verdict.json` SSOT → `dg backprop` fail-closed 반영 |
| **Layer 4 · 온디맨드 자문** | 계획(G1) · 오류 2회(G2) · 완료(G3) 3관문 | 단일 판정 마커 응답 후 즉시 `hc kill; hc rm` 정리 |

> [!NOTE]
> **역할 분리 & 워커 실행 계약**  
> 판정·측정(`dg route` · 게이트 · `dg wrap` 텔레메트리 → `~/.local/state/dgate/decision.db`)은 `hc` 없이 단독 동작하고, 세션 제어(`hc run/wait/send/kill`)와 리드 콘솔은 `hc` 위에서 동작합니다. 모든 외부 워커는 `hc run --bg -- dg wrap ...`으로 기동하며(`nohup`/`disown` 분리·무래핑 실행 금지), 장기 무인 실행은 [docs/autonomous-run-contract.md](docs/autonomous-run-contract.md)를 따릅니다.

---

## 0토큰 Sublead 파이프라인 & CLI

<p align="center">
  <img src="./assets/readme/pipeline-ko.svg" width="100%" alt="dgate 0토큰 Sublead 파이프라인 상태머신 — explore, coder, verifier, rework/G3를 거쳐 READY_PR 또는 exit 3 에스컬레이션">
</p>

`--repo`로 어느 로컬 저장소에서나 다중 task·PR 위임 개발을 실행합니다(플레이북: [docs/WORKFLOW.md](docs/WORKFLOW.md)):

```bash
dg dispatch --task-kind multi_edit --repo /path/to/your-project --dry-run
```

- **`dg pipeline init|step|status|run`** — 상주 sublead LLM의 기계적 상태 전이 토큰 낭비(~70%)를 제거하는 **0토큰 결정적 상태머신**([docs/sublead-pipeline-design.md](docs/sublead-pipeline-design.md)). `.herdr/pipelines/<fork_id>.json` 기반으로 `explore → coder → verifier(이종 모델 강제) → rework/g3 → READY_PR`까지 자동 구동하고, 예산 소진·`verdict=human`·프로토콜 위반 시에만 `exit 3`으로 단발 에스컬레이션(1~2턴)을 트리거합니다.
- **`dg suggest-sublead`** — `decision.db` 3축 신호 또는 착수 전 `--scopes <p1,p2,...>`로 비겹침 병렬 그룹 수와 sublead 분리 여부를 LLM 호출 0회로 판정합니다([docs/sublead-design.md](docs/sublead-design.md)).
- **`dg suggest-session`** — 코더 세션의 **에페머럴(1작업 1세션) vs Warm 재사용(프롬프트 캐시)**을 LLM 호출 0회로 판정합니다(`verifier`/`advisor`는 항상 에페머럴, 연속 실패 2회·컴팩션·5작업/35턴·1차 통과율 <70% 시 자동 리셋).
- **`dg merge-train`** — strict 브랜치 보호 환경에서 `READY_PR`들을 직렬 머지하며 CI 재실행·sublead 머지 차단 가드를 적용합니다.
- **작업 문서 작성 동반 도구 (선택 · 단계별 조합)** — 신규 프로젝트·최초 진행 시에는 [sdd-tool](https://github.com/JakeB-5/sdd-tool)(`sdd init` → `/sdd-spec` · `/sdd-tasks`, `.sdd/`)으로 스펙·초기 작업 목록을 먼저 작성하고, 코드가 어느 정도 쌓인 뒤 후속 작업·트랙을 이어갈 때는 [todo-flow](https://github.com/JakeB-5/todo-flow)(`.todo-flow/`)를 사용합니다. `dgate`는 `.sdd/`와 `.todo-flow/` 체크박스를 모두 TUI/GUI/웹 할 일 패널에서 자동 인식하며 `dg setup --check`에서 환경에 맞게 안내합니다.
- **디스패처 & TODO 게이트** — `--brief-file <path>`는 `## Standards` · `## Spec` · `## Merge Danger`, `door: one-way|two-way`, `blast_radius`(≤500자, ≤64KB UTF-8)를 입구에서 기계 검증하며(템플릿: [docs/verifier-brief-template.md](docs/verifier-brief-template.md)), `--after <fork_id>`는 선행 fork가 닫힐 때까지 발행을 보류합니다. **배차 전 TODO 게이트**는 워커 투입을 거부하지 않고 TODO 미등록 저장소의 리드 프롬프트에 `[dgate TODO 작성 요청]`을 자동 주입(`todoGate` 메타데이터 포함)하며, `dg serve`는 `missing_todo` 상태의 살아 있는 리드에 자동 깨우기·수동 버튼으로 TODO 작성을 요청하고, `dg hook --collect`는 비표준 경로의 체크박스 `*todo*`/`*tasks*.md` 파일을 `.herdr/todo-path`에 자동 등록합니다.

<details>
<summary><b><code>dg</code> 서브커맨드 전체 참조 (30개 명령)</b></summary>

| 명령 | 용도 |
| :--- | :--- |
| `route` | LLM 0턴으로 `sharp`/`split` 라우팅 판정. `--roster`/`--profile` 지정 시 비용 인식 동적 `θ_sharp` 적용 |
| `gate` | route/tool-class 한 쌍의 진입 사후확률·하드 가드·강제 split 에스컬레이션 평가 |
| `close` | fork를 `ok` · `fail` · `rerouted` 상태로 종료 |
| `touch` | fork 하트비트 TTL 갱신 |
| `record` | 수동 EWMA 텔레메트리 표본 1건 기록(토큰·비용 메타데이터 선택) |
| `backprop` | 검증 `[FAIL]` 또는 `--verdict-file` 구조화 판정을 원본 fork에 fail-closed로 역전파 |
| `attempt` | fork `generation`/`attempt` 펜스 조회·증가 (`--bump-gen`) |
| `retro` | 다음 워커 브리프용 리덕션 실패 회고 생성 |
| `reconcile` | 종료된 `hc` 터미널과 열린 fork를 exit 코드로 대조·정산 |
| `settle-orphans` | reconcile 후 TTL 만료 고아 fork 정산 (`--no-hc` 선택) |
| `todo-location` | `<repo>/.herdr/todo-path` 등록·조회·해제 — 웹 TODO 패널 연동 (비표준 체크박스 `*todo*`/`*tasks*.md`는 `dg hook --collect`가 자동 등록) |
| `wrap` | 워커 명령을 스톨 워치독·산출물 계약·토큰/비용 수집·재시도·원자 SSOT 커밋으로 래핑 |
| `compact` | SQLite 결정 DB와 오래된 이벤트·통계 압축 |
| `stats` | 비용 및 중복 제거된 실행/대기 시간 읽기전용 통계 (`--cost`, `--timing`, `--days`) |
| `checkpoint` | git 네이티브 워크트리 스냅숏 `create`/`verify`/`restore` + SHA-256 manifest |
| `worktree` | `worktree remove` — 체크포인트 검증 전 삭제 물리 차단 (`exit 4`) |
| `report` | 읽기전용 규칙 후보 리포트 생성 — 프롬프트·코드·DB 자동 변경 없음 |
| `hook` | `--guard` fail-closed 읽기전용/자원 가드 · `--collect` fail-open 텔레메트리 + 비표준 TODO 위치 자동 등록 |
| `setup` | 환경 점검, 대화형 roster 생성, opt-in 레포 훅/계약 설치 (`--check`, `--json`, `--yes`, `--force`, `--repo`) |
| `dispatch` | `--brief-file` · `--after` · roster · 워크트리 상한 게이트 + 미등록 시 비차단 TODO 작성 요청 자동 주입으로 fork/명령 발급 |
| `dispatch-mode` | `delegate_swarm` wrap의 `off`/`strict` dispatch 강제 모드 조회·설정 |
| `explore` | 저비용 읽기전용 `explore` 슬롯에 조사 위임 (`--bg`는 `hc run --bg` 사용) |
| `send` | 전달 확인·재시도가 있는 `hc` 메시지 전송 (`--attempts`), 미확인 시 nonzero 종료 |
| `reap` | 종료된 유휴 `hc` 터미널 정리 (`--minutes`, `--role`, `--owner`, `--dry-run`) |
| `suggest-sublead` | LLM 0호출로 병렬 worktree 분할과 sublead 수 추천 |
| `suggest-session` | LLM 0호출로 ephemeral vs warm-reuse 세션 수명 정책 판정 |
| `pipeline` | 결정적 0토큰 sublead 상태머신 `init`/`step`/`status`/`run` |
| `merge-train` | CI 재확인과 sublead 머지 차단을 적용한 직렬 PR 머지 트레인 |
| `footprint` | 파일시스템 증가·DB 누적·워커 범위 밖 쓰기 `scan`/`show` |
| `serve` | localhost SSE 웹 대시보드 — KLIC Dark/Light 테마, 헤더 Decision Gate 스위치, 설정 모달, Cloudflare Access, `missing_todo`/유휴/단독 auto-wake 제어 |

</details>

---

## 모델·구독 가변 설정 (`roster.json`)

역할↔모델 바인딩은 전부 외부 설정으로 분리돼 있습니다. **구독·쿼터 상황이 바뀌면 설정 파일 하나만 교체합니다.**

```text
--roster <path>  >  HERDR_ROSTER_PATH  >  <repo>/.herdr/roster.json  >  ~/.config/herdr-quad/roster.json  >  내장 기본값 (quota-saver)
```

무작정 손으로 복사하기보다 **`dg setup`**부터 시작하세요. 터미널에서 실행하면 설치된 CLI를 자동 감지하는 대화형 위저드가 맞춤 `roster.json`을 만들 수 있습니다. `dg setup --check`와 비TTY 실행은 읽기전용입니다. 안전 자동화 모드는 명시적으로 구분됩니다:

- `dg setup --yes`는 권장 안전 경로를 자동 수락하지만 **유효한 기존 `roster.json`은 보존**합니다.
- `dg setup --yes --force`는 유효한 기존 roster까지 감지된 추천값으로 의도적으로 덮어씁니다.
- 전역 설정 디렉터리가 `~/.config/herdr-quad/`인 이유는 v1 설정 네임스페이스를 하위호환으로 유지하기 때문입니다. `dgate` v2도 같은 경로를 읽으며, 별도 제품 DB라는 뜻은 아닙니다.

아래 시작 프로필은 [`.herdr/roster.example.json`](.herdr/roster.example.json)의 실제 스키마를 따르는 복사·붙여넣기 가능한 JSON입니다. 자리표시자 대신 CLI 기본 모델을 쓰는 슬롯은 `model` 필드를 생략했습니다:

```json
{
  "defaultProfile": "quota-saver",
  "profiles": {
    "quota-saver": {
      "dailyTurnBudgets": { "agy": 0 },
      "roles": {
        "lead": { "cli": "pi", "thinking": "max" },
        "explore": { "cli": "pi", "thinking": "medium", "readonly": true },
        "coder": { "cli": "devin", "permissionMode": "auto" },
        "verifier": { "cli": "pi", "thinking": "max", "readonly": true },
        "advisor": { "cli": "pi", "thinking": "high", "readonly": true, "onDemand": true, "quotaBucket": "pi" }
      }
    }
  }
}
```

| 내장 프로필 | 구성 | 비고 |
| :--- | :--- | :--- |
| `quota-saver` *(기본)* | `lead` · `verifier` · `advisor` 모두 `pi` (advisor 온디맨드) | `agy` 상시·온디맨드 모두 0 |
| `agy-quad` *(opt-in)* | `lead` · `verifier` · `advisor` 모두 `agy` 상시 | 일일 예산 초과 시 `quota-saver`로 자동 강등 |

- 미지정 필드는 내장 기본값을 상속하며 `"cli": "custom"`으로 임의의 로컬 터미널 CLI(`codex` · `opencode` · `aider` 등)를 바인딩합니다.
- `pricing.relativeCost`(선택) 지정 시 상수 `0.70` 대신 비용 인식 동적 `θ_sharp = clamp((C_eff(explore)+C_switch)/(C_eff(lead)+C_switch), 0.70, 0.90)`을 산출합니다.

<details>
<summary><b>환경변수 전체 참조 (분류별)</b></summary>

변수별 상세 매뉴얼은 [docs/reference/environment-variables.md](docs/reference/environment-variables.md)에 있습니다.

### 데이터베이스

| 변수 | 용도 |
| :--- | :--- |
| `DGATE_DB_PATH` | 기본 SQLite 결정 DB 경로 오버라이드 (기본 `~/.local/state/dgate/decision.db`; 명시 `--db`가 모든 env보다 우선) |
| `DECISION_ORCHESTRATOR_DB_PATH` | v1 하위호환용 레거시 DB 경로 별칭 |
| `GEMINI_TRICK_DB_PATH` | 더 오래된 v1 하위호환용 레거시 DB 경로 별칭 |

### Decision API

| 변수 | 용도 |
| :--- | :--- |
| `DECISION_API` | `off`(기본, 네트워크 0) · `shadow`(병행 평가만) · `on`(하드 가드 뒤 콜드스타트 `basis:prior` 적용) |
| `GEMINI_DECISION_API_KEY` | Primary Google Decision API 키 — `x-goog-api-key` 헤더로만 전송. Primary·Fallback 키가 모두 없거나 공백이면 `DECISION_API=off` 강등 |
| `DECISION_API_BASE_URL` | Primary 엔드포인트 오버라이드 (기본 `https://generativelanguage.googleapis.com`) |
| `DECISION_API_MODEL` | Primary 모델 오버라이드 (기본 `gemini-decision-2`) |
| `DECISION_API_TIMEOUT_MS` | Primary 요청 타임아웃 ms (기본 `3000`, `50–30000` 클램프) |
| `TYPESAFE_API_KEY` | 선택 TypeSafe Jev 폴백 키(`JEV_API_KEY` 별칭) — `Authorization: Bearer` 헤더 전용. `gemini-decision-2` 실패 시 자동 폴백(Primary 키 미설정 시 단독 동작) |
| `DECISION_API_FALLBACK_BASE_URL` | Fallback 엔드포인트 오버라이드 (기본 `https://api.typesafe.ai/v1/systemone`) |
| `DECISION_API_FALLBACK_MODEL` | Fallback 모델 오버라이드 (기본 `jev-latest`) |
| `DECISION_API_FALLBACK_TIMEOUT_MS` | Fallback 요청 타임아웃 ms (기본 `DECISION_API_TIMEOUT_MS` 상속, `50–30000` 클램프) |

> 로컬 대시보드 오버라이드: `dg serve` 헤더의 Decision Gate 스위치와 설정 모달에서 비시크릿 옵션은 `decision-api.json`에, 쓰기 전용 API 키는 `secrets.env`(`chmod 600`)에 영속화됩니다(명시적 환경변수가 설정된 경우 env가 우선).

### 가드·역할

| 변수 | 용도 |
| :--- | :--- |
| `HERDR_ROLE` | 가드·수명주기 규칙이 사용하는 역할 식별자 (`lead`, `sublead`, `verifier` 등) |
| `HERDR_READONLY` | `1`이면 fail-closed 읽기전용 가드 활성화 |
| `HERDR_DELEGATE_MODE` | `hc`이면 내장 서브에이전트 위임 도구를 막고 워커 생성을 `hc`로 단일화 |
| `HERDR_MERGE_GATE` | `1`이면 최근 advisor pass가 없는 머지·발행 명령 차단 |
| `HERDR_DB_WRITE` | `1`이면 PostToolUse 텔레메트리 기록 허용. 미설정이면 수집은 비활성 |
| `HERDR_CONVERSATION` | wrap/verdict 계산의 대화 소유 범위 |
| `HERDR_FORK_ID` | 워커와 verdict 검증에 전달되는 fork 소유 범위 |
| `HERDR_ROSTER_PATH` | 명시 `--roster` 다음 우선순위의 roster 경로 오버라이드 |

### Wrap·상한

| 변수 | 용도 |
| :--- | :--- |
| `DGATE_MAX_WORKTREES` | 워크트리 상한 오버라이드 (기본 `5`, 또는 저장소별 `.herdr/limits.json`) |
| `DGATE_MAX_SUBLEADS` | dispatch와 `suggest-sublead`가 사용하는 sublead 상한 |
| `DGATE_STALL_MS` | wrap 기본 스톨 감시 창 ms (기본 `300000`) |
| `DGATE_STALL_ACTION` | 기본 스톨 동작 `kill` 또는 `warn` (기본 `kill`) |
| `DGATE_WRAP_RETRY` | 일시 실패 기본 재시도 횟수 (기본 `1`, 범위 `0–5`) |
| `DGATE_PRICING_FILE` | 단가표 경로 (기본 `~/.config/herdr-quad/pricing.json`) |
| `DGATE_EXPLORE_WARN` | `0`이면 리드의 explore 위임 soft hint 비활성화 |
| `DGATE_TODO_AUTO_REGISTER` | `0`이면 PostToolUse(`dg hook --collect`)의 비표준 TODO 파일 `.herdr/todo-path` 자동 등록 비활성화 |

### Serve·Cloudflare Access

| 변수 | 용도 |
| :--- | :--- |
| `DGATE_CF_ACCESS_TEAM` | `dg serve` Cloudflare Access team/issuer 설정 — CLI 플래그 우선 |
| `DGATE_CF_ACCESS_AUD` | 허용 Cloudflare Access JWT audience — CLI 플래그 우선 |
| `DGATE_CF_ACCESS_EMAIL` | 허용 email claim — CLI 플래그 우선 |
| `DGATE_WAKE_STATE_FILE` | `dg serve` auto-wake 토글 영속화 파일 |

### 바이너리·도구

| 변수 | 용도 |
| :--- | :--- |
| `HC_BIN` | CLI 통합이 사용하는 `hc` 실행 파일 경로 오버라이드 |
| `PI_CODING_AGENT_DIR` | 격리 검증 워커의 `pi` 세션/usage 루트 (기본 `~/.pi/agent-verify`) |
| `DGATE_BIN_DIR` | `scripts/install-global.ts` 설치 대상 디렉터리 (기본 `~/.local/bin`) |
| `DG_COLLECT_BIN` | 선택적 pi `dg-collect` 확장이 사용하는 `dg` 바이너리 경로 |

> [!CAUTION]
> **API 키는 절대 이 저장소에 커밋하지 않습니다.** 키 주입은 환경변수로만 수행하며 `.env*` 파일은 `.gitignore`로 차단돼 있습니다.

</details>

---

## 보안·격리 설계

| 보호 계층 | 동작 방식 |
| :--- | :--- |
| **자원 가드 (사전 차단)** | `dg hook --guard`가 `git worktree add` 상한(기본 `5`, `.herdr/limits.json` `maxWorktrees` · `DGATE_MAX_WORKTREES`) 및 `writeRoots` 밖 셸 쓰기를 사전 차단합니다(샘플: [docs/limits.sample.json](docs/limits.sample.json)). |
| **Fail-Closed 읽기전용 가드** | `.agents/hooks.json`이 `HERDR_READONLY=1` 워커의 쓰기·위임·위험 플래그(`--dangerously-skip-permissions`)·제어문자 주입을 차단합니다(가드 오류 시에도 차단). |
| **Fail-Open 수집** | `PostToolUse` 텔레메트리 수집 실패는 워커 실행을 막지 않습니다. |
| **읽기전용 도구 제한** | `pi` 탐색 워커는 `--tools read,grep,find,ls --exclude-tools edit,write`가 자동 부여됩니다. |
| **세션 충돌 방지 & Dry-Run 격리** | 세션명 `^[a-z0-9_-]{1,32}$` + 6-hex 접미 검증; `--dry-run`은 `:memory:` SQLite DB만 사용합니다. |

<details>
<summary><b>상세 설계: <code>dg wrap</code> 워치독 · Fail-Closed Verdict · DDL v2 · 체크포인트 · 시크릿 3중 방어</b></summary>

- **실행 수명주기 & `dg wrap` 워치독** — 워커를 detached 프로세스 그룹으로 띄워 `commitWrapOutcome` 단일 트랜잭션과 `--expected-gen`/`--expected-attempt` 펜스로 원자 커밋합니다. 산출물 계약(`--require-artifact`, `--require-nonempty`), 스톨 감시(`--stall-ms 300s`, `--stall-action kill|warn`), CLI별 토큰·비용 수집(`pi` · `devin` · `agy` · `claude` · `codex` + 선택 단가표 [docs/pricing.sample.json](docs/pricing.sample.json)), 일시 오류 자동 재시도(`--retry`, 기본 `1`, 스톨·타임아웃 제외), `FailureCause` 11종 분류(`config_error`·`interrupted`는 EWMA 오염 격리)를 지원합니다.
- **Fail-Closed 구조화 Verdict & `dg retro`** — `.herdr/verify/<fork_id>-verdict.json`(`schema_version: 1`, `pass|rework|fail|human`, `P0|P1|P2|info`)의 스키마·fork_id/HEAD 결속·모순 판정을 `dg backprop`이 3중 검증하며(무효·Stale·Replay·`human`은 `exit 3` + `waiting_human`), `dg retro`가 다음 시도 브리프용 리덕션 회고를 생성합니다.
- **DDL v2 무중단 마이그레이션 & 시간 통계** — v1 DB를 열 때 `VACUUM INTO` 백업 후 단일 트랜잭션으로 `PRAGMA user_version = 2` 승격하며, `fork_intervals` 구간 합집합으로 병렬 워커 실행·대기 시간 중복을 제거합니다.
- **Git-Native 워크트리 체크포인트 & `dg report`** — `dg checkpoint create|verify|restore`가 바이너리 diff 패치와 untracked 원본(12MiB 상한)을 SHA-256 manifest로 검증하고, `dg worktree remove`는 검증 통과 전 삭제를 물리 차단합니다(`exit 4`, 우회 플래그 없음). `dg report`는 완전 읽기전용(`PRAGMA query_only`)으로 동작합니다.
- **시크릿 3중 방어** — 헤더 전용 키 전달(`x-goog-api-key`), 자식 env 최소 격리(`--sanitize-env`로 `*_API_KEY|_TOKEN|_SECRET|_PASSWORD|_PRIVATE_KEY` 제거), 전역 `redactSecrets` 리덕션.

</details>

---

## Rust v2 워크스페이스 & 선택적 GPUI 관제앱

dgate의 **유일한 구현체**입니다(Node v1 제거 완료, [docs/v2-ssot-migration.md](docs/v2-ssot-migration.md)). Cargo 워크스페이스 분리로 **헤드리스 CLI 빌드는 GUI 의존성을 전혀 컴파일하지 않습니다.**

```toml
default-members = ["crates/dgate-core", "crates/dgate-cli"]
```

- `cargo build --release`는 기본 멤버(`target/release/dg` · `target/release/dgate`)만 빌드합니다.
- `cargo build --release --workspace`는 CLI에 `dgate-tui`와 선택적 `dgate-gui`까지 함께 빌드합니다. `npm run build`도 정확히 이 명령을 실행합니다.
- **선택적 GPUI 데스크톱 관제앱 (`crates/dgate-gui`)**: [gpui 0.2.2](https://www.gpui.rs/) 기반 GPU 가속 네이티브 앱 — 저장소별 탭, 패널 드래그 리사이즈, 5-역할 라이브 텔레메트리, Sublead 클러스터, Decision Gate 바, 2단계 명시 확인 워커 정지 (`npm run gui:build` 또는 `npm run dgate-gui`).
- **CI 플랫폼 커버리지:** `dgate-gui`(GPUI 데스크톱 앱)는 macOS에서 `--workspace`로 CI 빌드·테스트되며, Linux·Windows CI는 `dgate-core` · `dgate-cli` · `dgate-tui`만 테스트합니다(Linux/Windows GUI 빌드는 플랫폼 의존적/선택 사항).

### 테스트 검증

| 대상 | 테스트 수 | 실행 명령 |
| :--- | :--- | :--- |
| **Rust 워크스페이스** (`dgate-core` 376 · `dgate-cli` 88 · `dgate-tui` 46 · `dgate-gui` 46 · 기준선) | **556건** | `cargo test --workspace` |
| **Node 스위트** (`tests/install-global.test.ts` 10 · `tests/onboarding-docs.test.ts` 10) | **20건** | `node --test tests/*.test.ts` |
| **전체 (CI 기준선)** | **576건** | `npm test` |
| **대시보드 UI 게이트** (Playwright Chromium: KLIC 토큰, Dark/Light DOM 대비 감사, 헤더/모달 접근성, 키 보안) | **16개 항목** | `npm run ui-gate` |

---

## 문서·매뉴얼 허브

먼저 [문서 허브](docs/README.md)를 열고, 역할에 맞는 가장 짧은 매뉴얼을 고르세요:

| 독자 / 목표 | 시작 문서 | 다음 문서 |
| :--- | :--- | :--- |
| 처음 사용자 | [Getting Started](docs/tutorials/getting-started.md) | [TUI & GUI Monitoring](docs/how-to/tui-and-gui-monitoring.md) |
| `hc` 없는 solo 개발자 | [Zero-hc Solo Onboarding](docs/tutorials/zero-hc-solo-onboarding.md) | [Troubleshooting](docs/reference/troubleshooting.md) |
| 멀티 CLI 팀 리드 | [First Parallel Run](docs/tutorials/first-parallel-run.md) | [Pipeline & Merge Train](docs/how-to/pipeline-and-merge-train.md) |
| 원격/웹 운영자 | [Web Dashboard & Remote Access](docs/how-to/web-dashboard-and-remote.md) | [Security & Guard Hooks](docs/how-to/security-and-guard-hooks.md) |
| AI 에이전트 통합자 | [`llms.txt`](llms.txt) | [`llms-full.txt`](llms-full.txt), [CLI Reference](docs/reference/cli-reference.md), [Environment Variables](docs/reference/environment-variables.md), [Exit Codes](docs/reference/exit-codes.md) |
| 아키텍처 독자 | [Architecture & Mental Model](docs/explanation/architecture-and-mental-model.md) | [Configuration Schemas](docs/reference/configuration-schemas.md) |

> [!TIP]
> **도움이 필요하면** [문서 허브](docs/README.md)에 30초 경로 선택표, “`hc` 없이 무엇이 되나?” 매트릭스, 전체 사이트맵, 첫날 검증 체크리스트가 있습니다. 실패 시에는 [Troubleshooting](docs/reference/troubleshooting.md)으로 바로 이동하고, 정확한 CLI 문법은 [CLI Reference](docs/reference/cli-reference.md)를 확인하세요. LLM에 저장소 맥락을 줄 때는 짧은 [`llms.txt`](llms.txt) 또는 전체 매뉴얼 [`llms-full.txt`](llms-full.txt)를 사용하면 됩니다.

---

## 라이선스·크레딧

- **라이선스** — [MIT License](LICENSE) (독립 구현된 Rust v2 코드베이스; 서드파티 Cargo 크레이트는 각 퍼미시브 라이선스 적용).
- **시각 레이아웃 영감** — 초기 TUI 토폴로지 구도는 [leecg39/Gemini_trick](https://github.com/leecg39/Gemini_trick)에서 시각적 영감을 받았으며, `dgate` v2의 모든 Rust 코드·Decision Gate·로스터·웹/GPUI 관제 화면은 독립적으로 구현했습니다.
- **설계 영감** — [Tencent/LoopForge](https://github.com/Tencent/LoopForge)의 실행 가드레일·체크포인트·텔레메트리 패턴([docs/loopforge-references.md](docs/loopforge-references.md)).
- **선택 동반 스킬** *(각 저장소 라이선스 적용)*: [mistology](https://github.com/chldbwnstm/mistology) · [NeverStuck](https://github.com/chldbwnstm/NeverStuck) · [sdd-tool](https://github.com/JakeB-5/sdd-tool) *(최초 진행)* · [todo-flow](https://github.com/JakeB-5/todo-flow) *(후속 작업)* · [Effort-Router](https://github.com/acc0mplish/Effort-Router)
