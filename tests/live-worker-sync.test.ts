/**
 * 목적: Live TUI Sync v2(`src/backend/liveWorkerSync.ts` + cli/렌더 배선) 단위 검증.
 * - `isWorkerTerminal`/`inferLiveWorkerSlot`: pi·dg wrap·devin·HERDR_ROLE 슬롯 판정,
 *   dg-monitor·셸 제외
 * - `extractRepoTag`/`matchesRepoScope`: 일반 경로·`.herdr/worktrees` 환원, 스코프 매칭
 * - `extractLastActivityLine`: ANSI 제거·`[hc]`/박스/스피너 스킵·시크릿 리덕션·절단
 * - `mergeLiveRosterLabels`: 라이브 오버라이드·watchedLead 보존·대기 라벨 복귀
 * - `createLiveRosterSyncer`: roster.json 핫리로드 + `hc` 오류 fail-safe (mock 실행기,
 *   라이브 `hc` 스폰 0회 — 전부 결정적)
 * - 렌더 헤더: `repo=<이름>` / `전체` 표기, 라이브 워커 카드 노출, 80/100/120/148열
 *   카운터 충돌 없음(우측 폭 선점산)
 * - 회귀 방지: 라이브 동기화(0·1 워커) 후 applyTranscriptStep 무동작(cards 3슬롯
 *   불변), working→done 전환(hc get 캐시 + 매 틱 ls 상태 병합), malformed hc ls JSON
 *   시 이전 워커 보존, 박스형 [hc] 푸터·겹선 테두리 스킵, 루트('/') 스코프, ksh/dash/pwsh 제외
 * - 동적 워커 와이어(1..4카드+초과 배지)·카드별 라이브 모션(펄스·부재 활성 바·스피너),
 *   라이브 역할 패널(verifier/advisor/lead) 활성화·침착 대기 복귀 검증
 * - 유출 스캔: 변경 파일에 홈 절대경로·키 패턴 0건
 */
import assert from 'node:assert/strict';
import * as fs from 'node:fs';
import * as os from 'node:os';
import * as path from 'node:path';
import { spawnSync } from 'node:child_process';
import { test } from 'node:test';
import {
  inferLiveWorkerSlotFromName,
  parseLiveWorkerSlot,
} from '../src/types.ts';
import {
  createLiveRosterSyncer,
  detectSubagentWarningFromTranscript,
  extractLastActivityLine,
  extractRecentIoFromTranscript,
  extractRepoTag,
  findWrapProcesses,
  inferLiveWorkerSlot,
  isActiveTopLevelSession,
  isObservableTerminal,
  isWorkerTerminal,
  matchesRepoScope,
  matchesSessionScope,
  mergeLiveRosterLabels,
  normalizeTopLevelWorker,
  parsePsRows,
  wrapProcToWorker,
  type HcTerminalDetail,
  type LiveWorkerInfo,
  type MergedLiveRoster,
} from '../src/backend/liveWorkerSync.ts';
import {
  applyTranscriptStep,
  type TranscriptStep,
  type TranscriptToolCall,
} from '../src/backend/transcriptMapper.ts';
import { createInitialState } from '../src/state/store.ts';
import { renderFrame } from '../src/ui/renderApp.ts';
import { computeLayout, type FullLayout } from '../src/ui/layout.ts';
import { applyLiveRolePanels, createLiveRoleTrail, formatElapsedMmss, resolveTuiScope } from '../src/cli.ts';
import type { RosterDisplayLabels } from '../src/types.ts';

const REPO_ROOT = path.resolve(import.meta.dirname, '..');

function makeBaseLabels(): RosterDisplayLabels {
  return {
    profileName: 'quota-saver',
    rosterSource: 'builtin',
    lead: 'pi:glm-5.3',
    explore: 'pi:deepseek-v4.1-flash',
    coder: 'devin',
    verifier: 'pi:deepseek-v4.1-flash',
    advisor: 'pi:glm-5.3',
  };
}

function makeWorker(partial: Partial<LiveWorkerInfo>): LiveWorkerInfo {
  return {
    slot: 'coder',
    badge: 'pi:glm-5.3 (실행 중)',
    shortModel: 'pi:glm-5.3',
    modelName: 'vendor/model-pro',
    address: 'tA',
    name: 'w-pi-x',
    cwd: '/tmp/my-repo',
    repoTag: 'my-repo',
    activity: '작업 실행 중',
    status: null,
    ...partial,
  };
}

async function waitFor(cond: () => boolean, timeoutMs = 4000, stepMs = 10): Promise<void> {
  const start = Date.now();
  while (!cond()) {
    if (Date.now() - start > timeoutMs) {
      throw new Error(`waitFor timeout after ${timeoutMs}ms`);
    }
    await new Promise((resolve) => setTimeout(resolve, stepMs));
  }
}

/** roster 탐색 환경 격리 — 실제 전역 roster·env 영향 차단 (복구 필수). */
function isolateRosterEnv(base: string): { restore: () => void } {
  const savedHrp = process.env.HERDR_ROSTER_PATH;
  const savedXdg = process.env.XDG_CONFIG_HOME;
  process.env.XDG_CONFIG_HOME = path.join(base, 'xdg');
  return {
    restore: () => {
      if (savedHrp === undefined) delete process.env.HERDR_ROSTER_PATH;
      else process.env.HERDR_ROSTER_PATH = savedHrp;
      if (savedXdg === undefined) delete process.env.XDG_CONFIG_HOME;
      else process.env.XDG_CONFIG_HOME = savedXdg;
    },
  };
}

function writeTempRoster(rosterPath: string, profile: string, leadCli: string, leadModel: string): void {
  fs.writeFileSync(
    rosterPath,
    JSON.stringify({
      defaultProfile: profile,
      profiles: {
        [profile]: { roles: { lead: { cli: leadCli, model: leadModel } } },
      },
    })
  );
}

// ---------------------------------------------------------------------------

test('1. inferLiveWorkerSlot — pi --model / dg wrap / devin / HERDR_ROLE / 모니터·셸 제외', () => {
  // (a) pi --model — 이름 w- 접두 → coder 슬롯, 화면 원문에서 활동 추출
  const pi = inferLiveWorkerSlot(
    {
      address: 't1',
      agent: 'pi',
      name: 'w-pi-glm-tui-live',
      state: 'live',
      cwd: '/tmp/my-repo',
      argv: [
        '/tools/pi',
        '--provider',
        'custom-provider',
        '--model',
        'vendor/model-pro',
        '--thinking',
        'max',
        '프롬프트',
      ],
    },
    '\x1b[32m테스트 12/12 통과\x1b[0m'
  );
  assert.equal(pi?.slot, 'coder');
  assert.equal(pi?.shortModel, 'pi:glm-5.3');
  assert.equal(pi?.badge, 'pi:glm-5.3 (실행 중)');
  assert.equal(pi?.modelName, 'vendor/model-pro');
  assert.equal(pi?.repoTag, 'my-repo');
  assert.equal(pi?.activity, '테스트 12/12 통과');

  // (b) dg wrap 래퍼 + env — 래퍼를 벗겨 실제 CLI·모델·HERDR_ROLE 슬롯 인식
  const wrapped = inferLiveWorkerSlot({
    address: 't2',
    agent: 'node',
    name: 'coder1-abc123',
    state: 'live',
    cwd: '/tmp/my-repo/.herdr/worktrees/coder1-abc123',
    argv: [
      'node',
      '/dg/dg.ts',
      'wrap',
      '--route',
      'tool_select',
      '--',
      'env',
      'HERDR_ROLE=coder',
      'HERDR_READONLY=1',
      '/tools/pi',
      '--model',
      'vendor/model-pro',
      '--no-approve',
      '작업',
    ],
  });
  assert.equal(wrapped?.slot, 'coder');
  assert.equal(wrapped?.shortModel, 'pi:glm-5.3');
  assert.equal(wrapped?.repoTag, 'my-repo');
  assert.equal(wrapped?.activity, '작업 실행 중'); // 화면 원문 없음 + status 없음 → 폴백

  // (c) devin — 모델 미지정 → CLI명 그대로 배지, status 폴백 활동
  const devin = inferLiveWorkerSlot({
    address: 't3',
    agent: 'devin',
    name: 'coder2-abc123',
    state: 'live',
    status: 'working',
    cwd: '/tmp/my-repo',
    argv: ['/tools/devin', '--permission-mode', 'auto', '--', '수정 반영'],
  });
  assert.equal(devin?.slot, 'coder');
  assert.equal(devin?.shortModel, 'devin');
  assert.equal(devin?.modelName, 'devin');
  assert.equal(devin?.badge, 'devin (실행 중)');
  assert.equal(devin?.activity, 'working 작업 중');

  // (d) HERDR_ROLE=verifier — argv 슬롯이 이름 규약보다 우선
  const verifier = inferLiveWorkerSlot({
    address: 't4',
    agent: 'pi',
    name: 'verify-abc123',
    state: 'live',
    cwd: '/tmp/my-repo',
    argv: [
      'env',
      'HERDR_ROLE=verifier',
      'HERDR_READONLY=1',
      '/tools/pi',
      '--model',
      'vendor/model-flash',
      '프롬프트',
    ],
  });
  assert.equal(verifier?.slot, 'verifier');
  assert.equal(verifier?.shortModel, 'pi:deepseek-v4.1-flash');

  // (e) HERDR_ROLE=carbon → advisor 슬롯 환원
  const advisor = inferLiveWorkerSlot({
    address: 't5',
    agent: 'pi',
    name: 'carbon-gate1-abc123',
    state: 'live',
    cwd: '/tmp/my-repo',
    argv: ['env', 'HERDR_ROLE=carbon', '/tools/pi', '--model', 'vendor/model-pro'],
  });
  assert.equal(advisor?.slot, 'advisor');

  // (f) lead — 이름 규약 (최상위만 lead, 하위 워커·부분문자열은 coder)
  const lead = inferLiveWorkerSlot({
    address: 't6',
    agent: 'pi',
    name: 'lead-abc123',
    state: 'live',
    cwd: '/tmp/my-repo',
    argv: ['env', 'HERDR_ROLE=lead', '/tools/pi', '--model', 'vendor/model-pro'],
  });
  assert.equal(lead?.slot, 'lead');

  for (const [name, parent, expected] of [
    ['w-live-lead-rust', 't165', 'coder'],
    ['w-live-lead-node', 't165', 'coder'],
    ['w-fix-advisor-width', 't165', 'coder'],
    ['w-fix-verify-panel', 't165', 'coder'],
    ['w-fix-explore-layout', 't165', 'coder'],
    ['lead-sub', 't165', 'coder'],
    ['lead-top', undefined, 'lead'],
    ['verify-1', 't165', 'verifier'],
    ['w-verifier', 't165', 'verifier'],
    ['advisor-1', 't165', 'advisor'],
    ['exp-2', 't165', 'explore'],
    ['sublead-auth', 't165', 'sublead'],
    ['sub-2', 't165', 'sublead'],
    ['sublead', undefined, 'sublead'],
    ['submit-pr', 't165', 'coder'],
    ['submit-fix', undefined, 'coder'],
  ] as const) {
    const inferred = inferLiveWorkerSlot({
      address: `t-${name}`,
      agent: 'pi',
      name,
      parent,
      state: 'live',
      cwd: '/tmp/my-repo',
      argv: ['/tools/pi', '--model', 'vendor/model-pro'],
    });
    assert.equal(inferred?.slot, expected, `name=${name} parent=${parent ?? 'none'}`);
  }

  // (g) 모니터·셸·비라이브 제외 — 워커 집계 대상 아님
  assert.equal(isWorkerTerminal({ address: 'a', agent: 'node', name: 'dg-monitor', state: 'live' }), false);
  assert.equal(
    isWorkerTerminal({ address: 'a', agent: 'node', name: 'dg-monitor-myrepo', state: 'live', parent: 't9' }),
    false
  );
  assert.equal(isWorkerTerminal({ address: 'a', agent: 'node', name: 'mon-xyz', state: 'live' }), false);
  assert.equal(isWorkerTerminal({ address: 'a', agent: 'zsh', state: 'live' }), false);
  assert.equal(isWorkerTerminal({ address: 'a', agent: 'zsh', name: 'w-shell', state: 'live' }), false);
  assert.equal(isWorkerTerminal({ address: 'a', agent: 'antigravity', name: 'w-agy', state: 'live' }), false);
  assert.equal(isWorkerTerminal({ address: 'a', agent: 'pi', name: 'w-x', state: 'dead' }), false);
  assert.equal(isWorkerTerminal({ address: 'a', agent: 'pi', state: 'live' }), false); // 근거 없음

  // (h) 긍정 — 이름 접두 / parent+워커 CLI 에이전트
  assert.equal(isWorkerTerminal({ address: 'a', agent: 'pi', name: 'w-x', state: 'live' }), true);
  assert.equal(isWorkerTerminal({ address: 'a', agent: 'devin', parent: 't1', state: 'live' }), true);

  // (i) HERDR_ROLE=sublead — argv 우선 + parent 유무와 무관하게 sublead 유지(단일 리드 불변식: parent 없는 세션만 lead)
  const subleadNoParent = inferLiveWorkerSlot({
    address: 't7',
    agent: 'pi',
    name: 'w-auth-scope1',
    state: 'live',
    cwd: '/tmp/my-repo',
    argv: ['env', 'HERDR_ROLE=sublead', '/tools/pi', '--model', 'vendor/model-pro'],
  });
  assert.equal(subleadNoParent?.slot, 'sublead');

  const subleadWithParent = inferLiveWorkerSlot({
    address: 't8',
    agent: 'pi',
    name: 'w-auth-scope1',
    parent: 't165',
    state: 'live',
    cwd: '/tmp/my-repo',
    argv: ['env', 'HERDR_ROLE=sublead', '/tools/pi', '--model', 'vendor/model-pro'],
  });
  assert.equal(subleadWithParent?.slot, 'sublead');
});

test('2. extractRepoTag / matchesRepoScope — 일반 경로·워크트리 환원·스코프 판정', () => {
  assert.equal(extractRepoTag(null), 'unknown');
  assert.equal(extractRepoTag(''), 'unknown');
  assert.equal(extractRepoTag('   '), 'unknown');
  assert.equal(extractRepoTag('/a/b/my-repo'), 'my-repo');
  assert.equal(extractRepoTag('/a/b/my-repo/'), 'my-repo');
  assert.equal(extractRepoTag('/a/b/my-repo/.herdr/worktrees/coder1'), 'my-repo');
  assert.equal(extractRepoTag('/a/b/my-repo/.herdr/worktrees/coder1/'), 'my-repo');
  assert.equal(extractRepoTag('C:\\x\\my-repo\\.herdr\\worktrees\\wt1'), 'my-repo');

  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-scope-')));
  const other = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-other-')));
  try {
    const repoDir = path.join(tmp, 'my-repo');
    const sub = path.join(repoDir, 'src');
    const worktree = path.join(repoDir, '.herdr', 'worktrees', 'coder1');
    fs.mkdirSync(sub, { recursive: true });
    fs.mkdirSync(worktree, { recursive: true });

    assert.equal(matchesRepoScope(repoDir, repoDir), true);
    assert.equal(matchesRepoScope(sub, repoDir), true);
    assert.equal(matchesRepoScope(worktree, repoDir), true); // 워크트리도 소속 레포 스코프
    assert.equal(matchesRepoScope(other, repoDir), false); // 무관 레포
    assert.equal(matchesRepoScope(path.join(other, 'sub'), repoDir), false);
    assert.equal(matchesRepoScope(sub, null), true); // 전역 관측
    assert.equal(matchesRepoScope(sub, undefined), true);
    assert.equal(matchesRepoScope(null, repoDir), false); // cwd 미상 + 스코프 지정
    assert.equal(matchesRepoScope(undefined, undefined), true);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
    fs.rmSync(other, { recursive: true, force: true });
  }
});

test('3. extractLastActivityLine — ANSI 제거·[hc]/박스/스피너 스킵·리덕션·절단', () => {
  // ANSI 색상 코드 제거
  assert.equal(extractLastActivityLine('\x1b[32m테스트 12/12 통과\x1b[0m'), '테스트 12/12 통과');
  assert.equal(extractLastActivityLine('\x1b]0;title\x07\x1b[1m실제 작업\x1b[0m'), '실제 작업');

  // 아래→위 훑기: 빈 줄·[hc] 상태줄·스피너·구분선 건너뛰고 의미 줄 선택
  const screen = [
    '⠋',
    '┌──────────────┐',
    '[hc] t18s · live · pi',
    '   ',
    '\x1b[1m\x1b[32m검증 통과: 12/12\x1b[0m',
    '[hc] done',
    '⠹',
    '─ ─ ─ ─ ─',
  ].join('\n');
  assert.equal(extractLastActivityLine(screen), '검증 통과: 12/12');

  // 박스 내부 텍스트 가장자리 장식 제거
  assert.equal(extractLastActivityLine('│ 패치 적용 중 │'), '패치 적용 중');

  // 시크릿 리덕션 — sk-… / AIza… / Bearer
  const sk = extractLastActivityLine('curl -H "Authorization: Bearer sk-abcdefghijklmnop1234" https://x.io');
  assert.ok(sk !== null && !sk.includes('sk-abcdefghijklmnop1234'), `sk leaked: ${sk}`);
  assert.ok(sk !== null && sk.includes('<redacted>'));
  const googleKey = extractLastActivityLine('export KEY=AIzaSyD-12345678901234567890x 완료');
  assert.ok(googleKey !== null && !googleKey.includes('AIzaSyD'), `AIza leaked: ${googleKey}`);

  // 절단 — maxChars(68) 초과 시 … 마감
  const long = extractLastActivityLine('x'.repeat(100));
  assert.equal(long?.length, 68);
  assert.ok(long?.endsWith('…'));
  assert.equal(extractLastActivityLine('y'.repeat(50), 10)?.length, 10);

  // 의미 줄 전무 → null
  assert.equal(extractLastActivityLine('⠋\n⠙\n\n─ ─ ─\n[hc] idle'), null);
  assert.equal(extractLastActivityLine(''), null);
  assert.equal(extractLastActivityLine(null), null);
  assert.equal(extractLastActivityLine('┌────────┐\n└────────┘'), null);
});

test('4. mergeLiveRosterLabels — 라이브 오버라이드·watchedLead 보존·대기 복귀', () => {
  const base = makeBaseLabels();
  const baseSnapshot = JSON.stringify(base);

  // (a) 라이브 verifier가 대기 배지를 덮고, 모델 플래그는 실측 원문으로
  const merged = mergeLiveRosterLabels(base, null, [
    makeWorker({
      slot: 'verifier',
      shortModel: 'pi:glm-5.3',
      badge: 'pi:glm-5.3 (실행 중)',
      modelName: 'vendor/model-pro',
      name: 'verify-abc',
      address: 'tV',
    }),
  ]);
  assert.equal(merged.labels.verifier, 'pi:glm-5.3');
  assert.equal(merged.verifierModelName, 'pi:glm-5.3');
  assert.equal(merged.verifierModelFlag, '--model vendor/model-pro');
  assert.equal(merged.labels.coder, 'devin'); // 무관 슬롯은 대기 유지
  assert.equal(merged.labels.lead, 'pi:glm-5.3');
  assert.equal(merged.activeWorkerCount, 1);

  // base 원본 미변형 (오염 방지)
  assert.equal(JSON.stringify(base), baseSnapshot);

  // (b) watchedLead 우선 — 라이브 lead 워커가 있어도 관측 중 배지 보존
  const mergedWatched = mergeLiveRosterLabels(base, 'Antigravity (현재 세션)', [
    makeWorker({ slot: 'lead', name: 'lead-abc', address: 'tL' }),
  ]);
  assert.equal(mergedWatched.labels.lead, 'Antigravity (현재 세션)');

  // (c) 워커 종료(빈 배열) → 대기 라벨로 자동 복귀
  const reverted = mergeLiveRosterLabels(base, null, []);
  assert.deepEqual(reverted.labels, base);
  assert.equal(reverted.verifierModelFlag, 'pi:deepseek-v4.1-flash'); // 배지 폴백
  assert.equal(reverted.leadModelFlag, 'pi:glm-5.3');
  assert.equal(reverted.activeWorkerCount, 0);

  // (d) 라이브 lead(모델 실측) — watchedLead 부재 시에만 모델명·플래그 반영
  const mergedLead = mergeLiveRosterLabels(base, null, [
    makeWorker({ slot: 'lead', name: 'lead-abc', address: 'tL2' }),
  ]);
  assert.equal(mergedLead.labels.lead, 'pi:glm-5.3');
  assert.equal(mergedLead.leadModelName, 'pi:glm-5.3');
  assert.equal(mergedLead.leadModelFlag, '--model vendor/model-pro');

  // (e) 동일 슬롯 다중 워커 — 첫 워커 우선(표기 안정)
  const multi = mergeLiveRosterLabels(base, null, [
    makeWorker({ slot: 'coder', shortModel: 'devin', modelName: 'devin', address: 'c1' }),
    makeWorker({ slot: 'coder', address: 'c2' }),
  ]);
  assert.equal(multi.labels.coder, 'devin');
  assert.equal(multi.activeWorkerCount, 2);
});

test('5. createLiveRosterSyncer — roster.json 핫리로드 + hc 오류 fail-safe', async () => {
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-hot-')));
  const env = isolateRosterEnv(tmp);
  const rosterPath = path.join(tmp, 'roster.json');
  process.env.HERDR_ROSTER_PATH = rosterPath;
  writeTempRoster(rosterPath, 't-profile-a', 'claude', 'claude-sonnet-4-6');
  const updates: MergedLiveRoster[] = [];
  const syncer = createLiveRosterSyncer({
    repoDir: tmp,
    repoFilterDir: null,
    getWatchedLead: () => null,
    onUpdate: (m) => updates.push(m),
    intervalMs: 25,
    execRunner: async (_file, args) => {
      // hc 미설치/오류 상황 — ls부터 실패
      throw Object.assign(new Error(`spawn ${args[0]} ENOENT`), { code: 'ENOENT' });
    },
  });
  try {
    await waitFor(() => updates.length >= 1);
    // fail-safe: 예외 전파 없이 대기 라벨 방송, 워커 0
    assert.equal(updates[0]!.labels.profileName, 't-profile-a');
    assert.equal(updates[0]!.labels.lead, 'claude:sonnet-4-6');
    assert.equal(updates[0]!.workers.length, 0);

    // roster.json 중간 교체 — mtime/size 서명 변화 감지 → 핫리로드
    const before = updates.length;
    writeTempRoster(rosterPath, 't-profile-b', 'pi', 'vendor/model-pro');
    await waitFor(
      () => updates.length > before && updates[updates.length - 1]!.labels.profileName === 't-profile-b'
    );
    assert.equal(updates[updates.length - 1]!.labels.lead, 'pi:glm-5.3');
  } finally {
    syncer.stop();
    env.restore();
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('6. createLiveRosterSyncer — live 워커 수집·스코프 필터·활동 캡처·캐시·stop', async () => {
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-live-')));
  const outside = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-out-')));
  const env = isolateRosterEnv(tmp);
  const rosterPath = path.join(tmp, 'roster.json');
  process.env.HERDR_ROSTER_PATH = rosterPath;
  writeTempRoster(rosterPath, 't-live-prof', 'claude', 'claude-sonnet-4-6');

  const repoDir = path.join(tmp, 'my-repo');
  fs.mkdirSync(repoDir, { recursive: true });

  const lsJson = JSON.stringify({
    terminals: [
      { address: 'tA', agent: 'pi', name: 'w-pi-x', parent: 't0', state: 'live', status: 'working', cwd: repoDir },
      { address: 'tB', agent: 'devin', name: 'coder1-x', parent: 't0', state: 'live', cwd: outside }, // 스코프 밖
      { address: 'tC', agent: 'zsh', state: 'live', cwd: repoDir }, // 셸 제외
      { address: 'tD', agent: 'node', name: 'dg-monitor', parent: 't0', state: 'live', cwd: repoDir }, // 모니터 제외
    ],
  });
  const getA = JSON.stringify({
    address: 'tA',
    agent: 'pi',
    name: 'w-pi-x',
    state: 'live',
    cwd: repoDir,
    status: { app: 'pi', state: 'working' }, // hc get은 객체형 status
    argv: ['/b/pi', '--model', 'vendor/model-pro', '프롬프트'],
  });
  const readA = '[hc] tA · live\n⠹\n테스트 3/3 통과';

  let getCalls = 0;
  const updates: MergedLiveRoster[] = [];
  const syncer = createLiveRosterSyncer({
    repoDir: tmp,
    repoFilterDir: tmp, // 스코프 = tmp (my-repo 포함, outside 제외)
    getWatchedLead: () => null,
    onUpdate: (m) => updates.push(m),
    intervalMs: 25,
    execRunner: async (_file, args) => {
      if (args[0] === 'ls') return lsJson;
      if (args[0] === 'get') {
        getCalls++;
        return getA;
      }
      if (args[0] === 'read' && args[1] === 'tA') return readA;
      return '{}';
    },
  });
  try {
    await waitFor(() => updates.some((m) => m.workers.length === 1));
    const merged = updates.find((m) => m.workers.length === 1)!;
    const w = merged.workers[0]!;
    assert.equal(w.address, 'tA'); // 스코프·셸·모니터 필터 후 1개만
    assert.equal(w.shortModel, 'pi:glm-5.3');
    assert.equal(w.repoTag, 'my-repo');
    assert.equal(w.status, 'working'); // 객체형 status 정규화
    assert.equal(w.activity, '테스트 3/3 통과'); // [hc]·스피너 스킵 후 활동
    // 라이브 coder 오버라이드 — 대기 'devin' → 'pi:glm-5.3', lead는 대기 유지
    assert.equal(merged.labels.coder, 'pi:glm-5.3');
    assert.equal(merged.labels.lead, 'claude:sonnet-4-6');
    assert.equal(merged.activeWorkerCount, 1);

    // `hc get` 상세 캐시 — 주소별 1회만 조회
    const ticks = updates.filter((m) => m.workers.length === 1).length;
    await waitFor(() => updates.filter((m) => m.workers.length === 1).length > ticks + 1);
    assert.equal(getCalls, 1);

    // stop() 후 방송 중단
    const countAtStop = updates.length;
    syncer.stop();
    await new Promise((resolve) => setTimeout(resolve, 120));
    assert.equal(updates.length, countAtStop);
  } finally {
    syncer.stop();
    env.restore();
    fs.rmSync(tmp, { recursive: true, force: true });
    fs.rmSync(outside, { recursive: true, force: true });
  }
});

test('7. renderApp 헤더·워커 카드 — repo=<이름> / 전체 표기 + 라이브 카드 노출', () => {
  // --repo 지정 watch — repo=<이름>
  const scoped = createInitialState('watch');
  scoped.repoScopeLabel = 'my-repo';
  const scopedText = renderFrame(scoped, 148, 43).toPlainString();
  assert.ok(scopedText.includes('repo=my-repo'), 'repo scope tag in header');

  // 전역 watch — '전체' 표기로 스코프 모호성 제거
  const globalWatch = createInitialState('watch');
  const globalText = renderFrame(globalWatch, 148, 43).toPlainString();
  assert.ok(globalText.includes(' · 전체'), 'global watch scope marker');
  assert.ok(!globalText.includes('repo='), 'no repo tag without --repo');

  // 비watch(demo) — 스코프 미지정 시 표기 없음
  const demo = createInitialState('demo');
  const demoText = renderFrame(demo, 148, 43).toPlainString();
  assert.ok(!demoText.includes('repo='), 'no repo tag in demo');
  assert.ok(!demoText.includes(' · 전체'), 'no global marker in demo');

  // 라이브 워커 카드 — [repoTag] + 모델 + 1줄 활동 표시
  const withCards = createInitialState('watch');
  withCards.cards = [
    {
      name: '[my-repo] w-pi-x · pi:glm-5.3',
      model: 'pi:glm-5.3',
      progress: 0,
      description: '테스트 3/3 통과',
      status: 'running',
    },
  ];
  const cardsText = renderFrame(withCards, 148, 43).toPlainString();
  assert.ok(cardsText.includes('[my-repo] w-pi-x'), 'worker card repo tag + name');
  assert.ok(cardsText.includes('테스트 3/3 통과'), 'worker card 1-line activity');
});

test('8. 유출 스캔 — 변경 파일에 홈 절대경로·키 패턴 0건', () => {
  // src 변경 파일 — 홈 절대경로·키 패턴 전부 검사
  const srcChanged = [
    'src/backend/liveWorkerSync.ts',
    'src/types.ts',
    'src/cli.ts',
    'src/ui/renderApp.ts',
    'src/ui/renderModal.ts',
  ];
  // 이 테스트 파일 자체 — 리덕션 검증용 가짜 키 fixture가 있으므로 경로 패턴만 검사
  const testChanged = ['tests/live-worker-sync.test.ts'];
  const leakPatterns: RegExp[] = [
    /\/Users\//,
    /sk-[A-Za-z0-9_-]{16,}/,
    /AIza[0-9A-Za-z_-]{20,}/,
    /gh[pousr]_[A-Za-z0-9]{20,}/,
  ];
  const pathOnly = [/\/Users\//];
  for (const rel of [...srcChanged, ...testChanged]) {
    const content = fs.readFileSync(path.join(REPO_ROOT, rel), 'utf8');
    const patterns = testChanged.includes(rel) ? pathOnly : leakPatterns;
    for (const re of patterns) {
      assert.ok(!re.test(content), `${rel} leaks ${re.source}`);
    }
  }
});

// ---------------------------------------------------------------------------
// 회귀 방지 (verify-tui-live.md 블로킹 3건 + 경계 케이스)

/** 트랜스크립트 매퍼의 SQLite SSOT 쓰기 격리 — 임시 DB로 돌린다(복구 필수). */
function makeDbEnv(): { restore: () => void } {
  const base = fs.mkdtempSync(path.join(os.tmpdir(), 'lws-db-'));
  const prevDb = process.env.GEMINI_TRICK_DB_PATH;
  const prevDgateDb = process.env.DGATE_DB_PATH;
  const prevDoDb = process.env.DECISION_ORCHESTRATOR_DB_PATH;
  process.env.GEMINI_TRICK_DB_PATH = path.join(base, 'decision.db');
  delete process.env.DGATE_DB_PATH;
  delete process.env.DECISION_ORCHESTRATOR_DB_PATH;
  return {
    restore: () => {
      if (prevDb === undefined) delete process.env.GEMINI_TRICK_DB_PATH;
      else process.env.GEMINI_TRICK_DB_PATH = prevDb;
      if (prevDgateDb === undefined) delete process.env.DGATE_DB_PATH;
      else process.env.DGATE_DB_PATH = prevDgateDb;
      if (prevDoDb === undefined) delete process.env.DECISION_ORCHESTRATOR_DB_PATH;
      else process.env.DECISION_ORCHESTRATOR_DB_PATH = prevDoDb;
      fs.rmSync(base, { recursive: true, force: true });
    },
  };
}

function plannerGrepStep(idx: number): TranscriptStep {
  const calls: TranscriptToolCall[] = [{ name: 'grep_search', args: { query: 'TODO' } }];
  return {
    step_index: idx,
    source: 'MODEL',
    type: 'PLANNER_RESPONSE',
    status: 'DONE',
    created_at: '2026-11-19T09:00:01Z',
    model: 'gemini-4-argon-high',
    tool_calls: calls,
  };
}

test('9. 라이브 동기화(0·1 워커) 후 applyTranscriptStep — 무동작 + cards 3슬롯 불변', async () => {
  const dbEnv = makeDbEnv();
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-tx-')));
  const env = isolateRosterEnv(tmp);
  const rosterPath = path.join(tmp, 'roster.json');
  process.env.HERDR_ROSTER_PATH = rosterPath;
  writeTempRoster(rosterPath, 't-tx-prof', 'claude', 'claude-sonnet-4-6');
  const repoDir = path.join(tmp, 'my-repo');
  fs.mkdirSync(repoDir, { recursive: true });

  let lsPayload = JSON.stringify({ terminals: [] }); // 페이즈 1: 워커 0
  const updates: MergedLiveRoster[] = [];
  const syncer = createLiveRosterSyncer({
    repoDir: tmp,
    repoFilterDir: null,
    getWatchedLead: () => null,
    onUpdate: (m) => updates.push(m),
    intervalMs: 25,
    execRunner: async (_file, args) => {
      if (args[0] === 'ls') return lsPayload;
      if (args[0] === 'get') {
        return JSON.stringify({
          address: 'tA',
          agent: 'pi',
          name: 'w-pi-x',
          state: 'live',
          cwd: repoDir,
          status: 'working',
          argv: ['/b/pi', '--model', 'vendor/model-pro'],
        });
      }
      return '[hc] tA\n그렙 실행 중';
    },
  });
  try {
    const state = createInitialState('watch');
    const cardsSnapshot = state.cards.map((c) => ({ ...c }));

    // 페이즈 1 — 워커 0건 동기화 후 트랜스크립트 도구 호출
    await waitFor(() => updates.some((m) => m.workers.length === 0));
    const merged0 = updates.at(-1)!;
    state.liveWorkers = merged0.workers.map((w) => ({
      name: `[${w.repoTag}] ${w.name} · ${w.shortModel}`,
      model: w.shortModel,
      progress: 0,
      description: w.activity,
      status: 'running' as const,
    }));
    assert.equal(state.liveWorkers.length, 0);
    assert.doesNotThrow(() => applyTranscriptStep(state, plannerGrepStep(1)));
    assert.equal(state.cards.length, 3, 'cards 3슬롯 불변 — 라이브 목록으로 덮지 않는다');
    assert.equal(state.cards[1]!.status, 'running'); // grep_search → grep 카드 갱신

    // 페이즈 2 — 워커 1건 동기화 후에도 동일 (구 버그: cards가 1장으로 줄며 throw)
    lsPayload = JSON.stringify({
      terminals: [
        { address: 'tA', agent: 'pi', name: 'w-pi-x', parent: 't0', state: 'live', status: 'working', cwd: repoDir },
      ],
    });
    await waitFor(() => updates.some((m) => m.workers.length === 1));
    const merged1 = updates.at(-1)!;
    state.liveWorkers = merged1.workers.map((w) => ({
      name: `[${w.repoTag}] ${w.name} · ${w.shortModel}`,
      model: w.shortModel,
      progress: 0,
      description: w.activity,
      status: 'running' as const,
    }));
    assert.equal(state.liveWorkers.length, 1);
    assert.equal(state.cards.length, 3);
    assert.doesNotThrow(() => applyTranscriptStep(state, plannerGrepStep(2)));
    assert.equal(state.cards.length, 3);
    assert.ok(state.cards[1]!.description.includes('grep_search'));

    // cards 원본 슬롯 이름은 라이브 동기화로 오염되지 않는다
    assert.deepEqual(
      state.cards.map((c) => c.name),
      cardsSnapshot.map((c) => c.name)
    );

    // 렌더 스모크 — 라이브 카드 1장 상태로 프레임 그리기 무동작 + 카드 노출
    const text = renderFrame(state, 120, 43).toPlainString();
    assert.ok(text.includes('w-pi-x'), '라이브 워커 카드 렌더');
  } finally {
    syncer.stop();
    env.restore();
    dbEnv.restore();
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('10. working→done 전환 — hc get 캐시 정적 유지 + 매 틱 ls 상태 병합', async () => {
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-done-')));
  const env = isolateRosterEnv(tmp);
  const rosterPath = path.join(tmp, 'roster.json');
  process.env.HERDR_ROSTER_PATH = rosterPath;
  writeTempRoster(rosterPath, 't-done-prof', 'claude', 'claude-sonnet-4-6');
  const repoDir = path.join(tmp, 'my-repo');
  fs.mkdirSync(repoDir, { recursive: true });

  let lsStatus = 'working'; // hc ls 틱마다 바뀌는 실측 상태
  let getCalls = 0;
  const updates: MergedLiveRoster[] = [];
  const syncer = createLiveRosterSyncer({
    repoDir: tmp,
    repoFilterDir: null,
    getWatchedLead: () => null,
    onUpdate: (m) => updates.push(m),
    intervalMs: 25,
    execRunner: async (_file, args) => {
      if (args[0] === 'ls') {
        return JSON.stringify({
          terminals: [
            { address: 'tA', agent: 'pi', name: 'w-pi-x', parent: 't0', state: 'live', status: lsStatus, cwd: repoDir },
          ],
        });
      }
      if (args[0] === 'get') {
        getCalls++;
        return JSON.stringify({
          address: 'tA',
          agent: 'pi',
          name: 'w-pi-x',
          state: 'live',
          cwd: repoDir,
          status: 'working', // hc get은 계속 working — 상태 갱신은 ls 병합으로만
          argv: ['/b/pi', '--model', 'vendor/model-pro'],
        });
      }
      return '[hc] tA\n작업 중';
    },
  });
  try {
    await waitFor(() => updates.some((m) => m.workers[0]?.status === 'working'));
    assert.equal(getCalls, 1, '상세는 주소별 1회만 조회(캐시)');

    // ls 상태가 working→done으로 바뀌면 다음 틱에 즉시 반영되어야 한다
    lsStatus = 'done';
    await waitFor(() => updates.some((m) => m.workers[0]?.status === 'done'));
    const doneMerged = [...updates].reverse().find((m) => m.workers[0]?.status === 'done')!;
    assert.equal(doneMerged.workers[0]!.repoTag, 'my-repo');
    assert.equal(getCalls, 1, '전환 후에도 hc get 재조회 없음 — 상태는 ls에서 병합');
    assert.equal(doneMerged.workers[0]!.shortModel, 'pi:glm-5.3', '캐시된 argv 정적 정보 유지');
  } finally {
    syncer.stop();
    env.restore();
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('11. malformed hc ls JSON — 이전 워커 보존(빈 방송·허위 종료 금지)', async () => {
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-badjson-')));
  const env = isolateRosterEnv(tmp);
  const rosterPath = path.join(tmp, 'roster.json');
  process.env.HERDR_ROSTER_PATH = rosterPath;
  writeTempRoster(rosterPath, 't-bad-prof', 'claude', 'claude-sonnet-4-6');
  const repoDir = path.join(tmp, 'my-repo');
  fs.mkdirSync(repoDir, { recursive: true });

  const goodLs = JSON.stringify({
    terminals: [
      { address: 'tA', agent: 'pi', name: 'w-pi-x', parent: 't0', state: 'live', status: 'working', cwd: repoDir },
    ],
  });
  const badLs = '{"terminals": [ {"address": "tA", "agent"'; // 잘린 JSON
  let lsPayload = goodLs;
  const updates: MergedLiveRoster[] = [];
  const syncer = createLiveRosterSyncer({
    repoDir: tmp,
    repoFilterDir: null,
    getWatchedLead: () => null,
    onUpdate: (m) => updates.push(m),
    intervalMs: 25,
    execRunner: async (_file, args) => {
      if (args[0] === 'ls') return lsPayload;
      if (args[0] === 'get') {
        return JSON.stringify({
          address: 'tA',
          agent: 'pi',
          name: 'w-pi-x',
          state: 'live',
          cwd: repoDir,
          argv: ['/b/pi', '--model', 'vendor/model-pro'],
        });
      }
      return '[hc] tA';
    },
  });
  try {
    await waitFor(() => updates.some((m) => m.workers.length === 1));
    const countWithWorker = updates.filter((m) => m.workers.length === 1).length;

    // 이후 틱 2회 이상을 malformed JSON으로 — 이전 워커가 그대로 보존되어야 한다
    lsPayload = badLs;
    await waitFor(() => updates.length > countWithWorker + 1);
    const after = updates.slice(countWithWorker);
    assert.ok(after.length >= 1, 'malformed 이후에도 방송은 계속된다');
    for (const m of after) {
      assert.equal(m.workers.length, 1, 'malformed ls로 워커 0건 방송 금지');
      assert.equal(m.workers[0]!.address, 'tA');
    }
  } finally {
    syncer.stop();
    env.restore();
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

// 회귀: '{}', '{"terminals":null}'은 스키마 무효 — 이전 워커 보존.
// 명시적 '{"terminals":[]}'만 rosters 클리어.
test("11.5 ls JSON 스키마 — '{}'·'{}' 아닌 terminals 무효 vs 명시적 빈 목록", async () => {
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-schema-')));
  const env = isolateRosterEnv(tmp);
  const rosterPath = path.join(tmp, 'roster.json');
  process.env.HERDR_ROSTER_PATH = rosterPath;
  writeTempRoster(rosterPath, 't-schema', 'claude', 'claude-sonnet-4-6');
  const repoDir = path.join(tmp, 'my-repo');
  fs.mkdirSync(repoDir, { recursive: true });

  const goodLs = JSON.stringify({
    terminals: [
      { address: 'tA', agent: 'pi', name: 'w-pi-x', parent: 't0', state: 'live', status: 'working', cwd: repoDir },
    ],
  });
  let lsPayload = goodLs;
  const updates: MergedLiveRoster[] = [];
  const syncer = createLiveRosterSyncer({
    repoDir: tmp,
    repoFilterDir: null,
    getWatchedLead: () => null,
    onUpdate: (m) => updates.push(m),
    intervalMs: 25,
    execRunner: async (_file, args) => {
      if (args[0] === 'ls') return lsPayload;
      if (args[0] === 'get') {
        return JSON.stringify({
          address: 'tA',
          agent: 'pi',
          name: 'w-pi-x',
          state: 'live',
          cwd: repoDir,
          argv: ['/b/pi', '--model', 'vendor/model-pro'],
        });
      }
      return '[hc] tA';
    },
  });
  try {
    await waitFor(() => updates.some((m) => m.workers.length === 1));

    // 1) '{}' — terminals 누락 → 무효 스키마, 이전 워커 보존
    lsPayload = '{}';
    await waitFor(() => updates.length > 1, 1000).catch(() => {});
    await new Promise((r) => setTimeout(r, 100));
    assert.ok(updates.length >= 1);
    assert.ok(
      updates.every((m) => m.workers.length === 1),
      "'{}' 응답으로 워커 0건 방송 금지"
    );

    // 2) '{"terminals":null}' — terminals 비배열 → 무효 스키마, 이전 워커 보존
    lsPayload = '{"terminals":null}';
    await new Promise((r) => setTimeout(r, 120));
    assert.ok(
      updates.every((m) => m.workers.length === 1),
      "'{\"terminals\":null}' 응답으로 워커 0건 방송 금지"
    );

    // 3) 명시적 '{"terminals":[]}' — 유효한 빈 목록, rosters 클리어
    lsPayload = '{"terminals":[]}';
    await waitFor(() => updates.some((m) => m.workers.length === 0));
    assert.ok(
      updates.slice(-3).some((m) => m.workers.length === 0),
      "명시적 '{\"terminals\":[]}' 는 워커 클리어"
    );
  } finally {
    syncer.stop();
    env.restore();
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('12. 헤더 80/100/120/148열 — repo 라벨·우측 카운터 충돌 없음', () => {
  for (const cols of [80, 100, 120, 148]) {
    const state = createInitialState('watch');
    state.repoScopeLabel = 'repo-smoke';
    const header = renderFrame(state, cols, 43)
      .toPlainString()
      .split('\n')
      .find((l) => l.includes('DGATE TUI'))!;
    assert.ok(header.includes('repo=repo-smoke'), `${cols}열: repo 라벨 온전`);
    assert.ok(
      !/repo=(LEAD|WORK|VERIF|ADV)/.test(header),
      `${cols}열: repo 라벨이 카운터를 덮지 않는다`
    );
    // 카운터가 그려지는 폭에서는 배지도 온전해야 한다
    if (header.includes('LEAD BUILDS')) {
      assert.ok(/LEAD BUILDS \[\d+\]/.test(header), `${cols}열: LEAD BUILDS 카운터 온전`);
      const repoIdx = header.indexOf('repo=repo-smoke');
      const leadIdx = header.indexOf('LEAD BUILDS');
      assert.ok(repoIdx >= 0 && leadIdx > repoIdx, `${cols}열: 라벨→카운터 순서(간격 유지)`);
    }
    // 120열 — 구 버그 재현 지점: 'repo=LEAD BUILDS [0]' 로 덮였던 자리
    if (cols === 120) {
      assert.ok(header.includes('LEAD BUILDS'), '120열: 카운터 노출');
      assert.ok(!header.includes('repo=LEAD BUILDS'), '120열 충돌 재현 없음');
    }
  }
});

test('13. 경계 — 박스형 [hc] 푸터·겹선 테두리·루트 스코프·ksh/dash/pwsh 제외', () => {
  // 박스로 감싼 [hc] 상태줄도 활동 줄이 아니라 스킵 — 가장자리 장식 제거 후 판정
  assert.equal(extractLastActivityLine('│ [hc] idle │'), null);
  assert.equal(extractLastActivityLine('║ [hc] t18s · live ║'), null);
  assert.equal(
    extractLastActivityLine('[hc] t18s\n╔════════╗\n║ 패치 적용 중 ║\n╚════════╝'),
    '패치 적용 중'
  );
  // 겹선(double-line) 테두리 전용 줄 — 본문 없음으로 스킵
  assert.equal(extractLastActivityLine('╚════════╝'), null);
  assert.equal(extractLastActivityLine('╠════╣'), null);
  assert.equal(extractLastActivityLine('╔════════╗\n╚════════╝'), null);

  // 루트('/') 스코프 — 모든 절대경로 하위를 포함해야 한다('//' 사고 방지)
  assert.equal(matchesRepoScope('/definitely/any/path', '/'), true);
  assert.equal(matchesRepoScope('/', '/'), true);
  assert.equal(matchesRepoScope(null, '/'), false); // cwd 미상 + 스코프 지정

  // 셸 확장 제외 — w- 접두가 있어도 ksh/dash/pwsh는 워커가 아니다
  for (const sh of ['ksh', 'dash', 'pwsh']) {
    assert.equal(
      isWorkerTerminal({ address: 'a', agent: sh, name: `w-${sh}`, state: 'live', parent: 't0' }),
      false,
      `${sh} 셸 제외`
    );
  }
});

// ---------------------------------------------------------------------------
// 동적 워커 와이어(1..N) + 라이브 카드 모션 + 역할 패널 동기화 (TUI Dynamic Wires)

const WIRE_CHARS = new Set(['─', '┌', '┐', '┬', '┴', '┼', '└', '┘', '│']);

/** 라이브 워커 N개가 붙은 watch 상태 — geometry 검증용은 idle(펄스 0)로 만든다. */
function makeLiveWatchState(n: number, status: 'running' | 'idle' = 'idle') {
  const state = createInitialState('watch');
  state.phase = '대기 중';
  state.swarmActive = status === 'running' ? n : 0;
  state.liveWorkers = Array.from({ length: n }, (_, i) => ({
    name: `wx${i + 1}`,
    model: 'pi:glm-5.3',
    progress: 0,
    description: `활동 ${i + 1}`,
    status,
  }));
  return state;
}

/** 148×43은 항상 전체 레이아웃 — 카드 슬롯 검증용 좁혀진 타입. */
function fullLayout148(visibleCardCount: number): FullLayout {
  return computeLayout(148, 43, visibleCardCount) as FullLayout;
}

test('14. 동적 워커 카드·와이어 — 1/2/3/4 워커 카드 수·스템·빈 슬롯 댕글링 없음', () => {
  // (a) 1..4 워커 — 카드 수·이름·각 카드로 향하는 스템(접합 문자) 존재
  for (const n of [1, 2, 3, 4]) {
    const state = makeLiveWatchState(n);
    const buf = renderFrame(state, 148, 43);
    const L = fullLayout148(n);
    assert.equal(L.cards.length, n, `${n}워커 → 카드 ${n}장`);
    const text = buf.toPlainString();
    for (let i = 0; i < n; i++) {
      assert.ok(text.includes(`wx${i + 1}`), `${n}워커: wx${i + 1} 카드 노출`);
    }
    for (let i = 0; i < n; i++) {
      const xs = L.cards[i]!.x + Math.floor(L.cards[i]!.w / 2);
      const outCh = buf.getCell(xs, L.fanOutY)?.ch;
      const inCh = buf.getCell(xs, L.fanInY)?.ch;
      assert.ok(outCh !== undefined && WIRE_CHARS.has(outCh), `${n}워커 카드${i} 팬아웃 스템: ${outCh}`);
      assert.ok(inCh !== undefined && WIRE_CHARS.has(inCh), `${n}워커 카드${i} 팬인 스템: ${inCh}`);
    }
  }

  // (b) 카드 1장 — 가로 레일 없이 곧장 세로 스템(빈 슬롯로 가로선 금지)
  const one = makeLiveWatchState(1);
  const oneBuf = renderFrame(one, 148, 43);
  const L1 = fullLayout148(1);
  const cx1 = L1.centerX;
  assert.equal(oneBuf.getCell(cx1, L1.fanOutY)?.ch, '│', '1워커: 중심 세로 스템');
  assert.equal(oneBuf.getCell(cx1 + 1, L1.fanOutY)?.ch, ' ', '1워커: 우측 가로 레일 없음');
  assert.equal(oneBuf.getCell(cx1 - 1, L1.fanOutY)?.ch, ' ', '1워커: 좌측 가로 레일 없음');

  // (c) 2워커 — 비어 있는 3번 슬롯 위치에 와이어가 남지 않는다(댕글링 금지)
  const two = makeLiveWatchState(2);
  const twoBuf = renderFrame(two, 148, 43);
  const L2 = fullLayout148(2);
  const L3 = fullLayout148(3);
  const x3 = L3.cards[2]!.x + Math.floor(L3.cards[2]!.w / 2);
  assert.equal(twoBuf.getCell(x3, L2.fanOutY)?.ch, ' ', '2워커: 빈 3번 슬롯 팬아웃 없음');
  assert.equal(twoBuf.getCell(x3, L2.fanInY)?.ch, ' ', '2워커: 빈 3번 슬롯 팬인 없음');
  const twoXs = L2.cards.map((r) => r.x + Math.floor(r.w / 2));
  for (const probe of [x3 - 1, x3 - 3, Math.floor((twoXs[1]! + x3) / 2)]) {
    assert.equal(twoBuf.getCell(probe, L2.fanOutY)?.ch, ' ', `2워커: 카드2 우측 여백(${probe})에 레일 없음`);
  }

  // (d) 5워커 — 최대 4카드 + '+1개 더' 오버플로 배지, 5번째 워커는 캔버스 미노출
  const five = makeLiveWatchState(5);
  const fiveText = renderFrame(five, 148, 43).toPlainString();
  assert.equal(fullLayout148(5).cards.length, 4, '5워커 → 카드 4장 상한');
  assert.ok(fiveText.includes('+1개 더'), '오버플로 배지 노출');
  assert.ok(!fiveText.includes('wx5'), '5번째 워커는 메인 캔버스에 그리지 않음');
});

test('15. 실행 중 워커 카드 라이브 모션 — 펄스·부재 활성 바·스피너가 simTime으로 움직인다', () => {
  // (a) 2번째 워커만 실행 — 프레임이 simTime에 따라 변한다(정지된 0% 바가 아님)
  const state = makeLiveWatchState(2);
  const baseCards = state.liveWorkers!;
  state.liveWorkers = [
    { ...baseCards[0]!, status: 'idle' as const },
    { ...baseCards[1]!, status: 'running' as const },
  ];
  const f1 = renderFrame({ ...state, simTime: 1.0 }, 148, 43).toPlainString();
  const f2 = renderFrame({ ...state, simTime: 2.7 }, 148, 43).toPlainString();
  assert.notEqual(f1, f2, '실행 중 2번째 워커 → simTime 변화가 프레임에 보인다');
  assert.ok(f2.includes('RUN'), '부재 진행률 → 활성 바 RUN 라벨');
  assert.ok(/[⠋⠙⠹⠸⠼⠴⠦⠧] 실행 중/.test(f2), '상태 줄 브라일 스피너');
  assert.ok(f1.includes('▪ 대기 중'), '대기 카드는 정지 상태');

  // (b) 실행 카드로 향하는 팬아웃 레일에만 ● 펄스 — 대기 카드 방향 레일은 잔잔
  const L2 = fullLayout148(2);
  const xs = L2.cards.map((r) => r.x + Math.floor(r.w / 2));
  const railRow1 = f1.split('\n')[L2.fanOutY]!;
  const railRow2 = f2.split('\n')[L2.fanOutY]!;
  assert.ok(railRow1.includes('●') || railRow2.includes('●'), '팬아웃 레일에 ● 펄스 헤드');
  for (const [row, label] of [[railRow1, 't=1.0'], [railRow2, 't=2.7']] as const) {
    const leftSeg = row.slice(xs[0]!, L2.centerX); // 대기 카드1 방향 — 펄스 없음
    assert.ok(!leftSeg.includes('●'), `${label}: 대기 카드 방향 레일에 펄스 0개`);
  }
  const fanInRow1 = f1.split('\n')[L2.fanInY]!;
  const fanInRow2 = f2.split('\n')[L2.fanInY]!;
  assert.ok(fanInRow1.includes('•') || fanInRow2.includes('•'), '팬인 레일에 • 되돌림 펄스');

  // (c) 가운데(2번째) 워커 펄스 — 3카드 배치에서 xs[1]===cx여도 접합점에 ●가 살아있다
  const three = makeLiveWatchState(3);
  const baseThree = three.liveWorkers!;
  three.liveWorkers = [
    { ...baseThree[0]!, status: 'idle' as const },
    { ...baseThree[1]!, status: 'running' as const },
    { ...baseThree[2]!, status: 'idle' as const },
  ];
  const L3 = fullLayout148(3);
  const midX = L3.cards[1]!.x + Math.floor(L3.cards[1]!.w / 2);
  assert.equal(midX, L3.centerX, '전제: 148열 3카드 중앙 카드 중심 === 파이프 중심축');
  for (const t of [0.3, 1.1, 2.5, 4.2]) {
    const buf = renderFrame({ ...three, simTime: t }, 148, 43);
    assert.equal(buf.getCell(midX, L3.fanOutY)?.ch, '●', `t=${t}: 가운데 워커 접합점 펄스 상시 노출`);
  }
});

test('15b. 실행 중 카드 모션 — 실측 텔레메트리(0%)와 35% 쉬머 모두 simTime으로 움직인다', () => {
  const state = makeLiveWatchState(3);
  const base = state.liveWorkers!;
  state.liveWorkers = [
    { ...base[0]!, status: 'running' as const, progress: 0, elapsedSec: 65, turn: 7 },
    { ...base[1]!, status: 'running' as const, progress: 35 },
    { ...base[2]!, status: 'idle' as const },
  ];
  const f1 = renderFrame({ ...state, simTime: 1.0 }, 148, 43).toPlainString();
  const f2 = renderFrame({ ...state, simTime: 2.7 }, 148, 43).toPlainString();
  assert.notEqual(f1, f2, 'running 0%·35% 카드 → simTime 변화가 프레임에 보인다');
  // 0% 라이브 카드 — 스피너 + 실측 MM:SS + 실측 turn 텔레메트리(빈 바 없음)
  assert.ok(/[⠋⠙⠹⠸⠼⠴⠦⠧] 실행 중 · 01:05( · turn 7)?/.test(f1), '0% 실행 카드 스피너+실행 중+실측 경과');
  assert.ok(f1.includes('01:05'), '0% 실행 카드 실측 경과 MM:SS');
  assert.ok(f1.includes('turn 7'), '0% 실행 카드 실측 turn 카운터');
  assert.ok(/\d{2}:\d{2}|RUN/.test(f1) || /\d{2}:\d{2}|RUN/.test(f2), '0% 실행 카드 활성 라벨');
  assert.ok(f1.includes('35%'), '35% 카드 진행 바 퍼센트');
  assert.ok(/[⠋⠙⠹⠸⠼⠴⠦⠧] 실행 중/.test(f2), '실행 상태줄 스피너');
  assert.ok(f1.includes('▪ 대기 중'), 'idle 카드는 침착 정지 텔레메트리');

  // 침착 대기 불변식 — 전부 idle이면 simTime이 달라도 프레임 100% 동일
  const idleState = makeLiveWatchState(3, 'idle');
  const c1 = renderFrame({ ...idleState, simTime: 1.0 }, 148, 43).toPlainString();
  const c2 = renderFrame({ ...idleState, simTime: 2.7 }, 148, 43).toPlainString();
  assert.equal(c1, c2, 'idle 카드만 있으면 simTime 무관 프레임 동일');
});

test('16. 라이브 역할 패널 동기화 — verifier/advisor/lead 활성화·완료·침착 복귀', () => {
  const state = createInitialState('watch');
  const trail = createLiveRoleTrail();
  const mergedOf = (workers: LiveWorkerInfo[]): MergedLiveRoster => ({
    labels: makeBaseLabels(),
    leadModelName: 'pi:glm-5.3',
    leadModelFlag: '--model vendor/model-pro',
    verifierModelName: 'pi:deepseek-v4.1-flash',
    verifierModelFlag: 'pi:deepseek-v4.1-flash',
    workers,
    activeWorkerCount: workers.filter((w) => w.status !== 'done').length,
  });

  // (a) verifier + advisor + 일반 워커 실행 → 각 역할 패널 활성
  applyLiveRolePanels(
    state,
    mergedOf([
      makeWorker({ slot: 'verifier', address: 'tV', status: 'working', activity: '12/12 검증 통과' }),
      makeWorker({ slot: 'advisor', address: 'tC', status: 'working', activity: '계획 조언 중' }),
      makeWorker({ slot: 'coder', address: 'tW', status: 'working' }),
    ]),
    trail
  );
  assert.equal(state.neonState, 'run', 'verifier 실행 → neonState run');
  assert.equal(state.neonProgress, 0, '라이브 검증 부재 진행률 → 0(활성 바 렌더)');
  assert.ok(state.neonLabel.includes('w-pi-x'), 'neon 라벨에 verifier 활동');
  assert.equal(state.advisorState, '자문 중', 'advisor 실행 → 자문 중');
  assert.equal(state.activeTrigger, 0, 'Advisor→Lead 와이어 트리거 활성');
  assert.equal(state.phase, '워커 실행 중', '워커 실행 중 Lead 표시');
  const runFrame = renderFrame({ ...state, simTime: 1.0, liveWorkers: [{ name: 'w', model: 'm', progress: 0, description: 'd', status: 'running' }] }, 148, 43).toPlainString();
  assert.ok(runFrame.includes('자문 중'), 'Advisor 패널 자문 중 렌더');

  // (b) lead 워커 실행 + verifier 완료(done) → phase 작업 중 + neon 잠깐 pass
  applyLiveRolePanels(
    state,
    mergedOf([
      makeWorker({ slot: 'lead', address: 'tL', status: 'working' }),
      makeWorker({ slot: 'verifier', address: 'tV', status: 'done' }),
    ]),
    trail
  );
  assert.equal(state.phase, '작업 중', 'lead 실행 → 작업 중');
  assert.equal(state.neonState, 'pass', 'verifier 완료 → pass');
  assert.equal(state.neonProgress, 100);
  applyLiveRolePanels(state, mergedOf([]), trail);
  assert.equal(state.neonState, 'idle', 'verifier 소멸 → idle 복귀');

  // (c) 전부 종료 상태 검증 — 침착 대기 복귀
  assert.equal(state.advisorState, '대기 중');
  assert.equal(state.activeTrigger, -1);
  assert.equal(state.phase, '대기 중');
  state.liveWorkers = [];
  state.swarmActive = 0;
  const calm1 = renderFrame({ ...state, simTime: 1.0 }, 148, 43).toPlainString();
  const calm2 = renderFrame({ ...state, simTime: 2.7 }, 148, 43).toPlainString();
  assert.equal(calm1, calm2, '0 실행 워커 → simTime만 바꾼 프레임은 동일(펄스·스피너 0)');
  assert.ok(!/[⠋⠙⠹⠸⠼⠴⠦⠧]/.test(calm1), '침착 상태에 스피너 없음');
});

test('18. per-worker 실측 경과 MM:SS — formatElapsedMmss 경계 + 라이브 카드 렌더', () => {
  // (a) 순수 포매터 — 0/84/3661초 및 음수·NaN 클램프
  assert.equal(formatElapsedMmss(0), '00:00');
  assert.equal(formatElapsedMmss(84), '01:24');
  assert.equal(formatElapsedMmss(3661), '01:01:01');
  assert.equal(formatElapsedMmss(-5), '00:00');
  assert.equal(formatElapsedMmss(Number.NaN), '00:00');

  // (b) 실행 중 라이브 카드 — elapsedSec 84초면 프레임에 01:24, 미지정이면 RUN 폴백
  const state = createInitialState('watch');
  state.phase = '워커 실행 중';
  state.swarmActive = 2;
  state.liveWorkers = [
    { name: 'wA', model: 'pi:glm-5.3', progress: 0, description: '활동 A', status: 'running', elapsedSec: 84 },
    { name: 'wB', model: 'pi:glm-5.3', progress: 0, description: '활동 B', status: 'running' },
  ];
  const text = renderFrame({ ...state, simTime: 1.2 }, 148, 43).toPlainString();
  assert.ok(text.includes('01:24'), 'elapsedSec=84 → 01:24 노출');
  assert.ok(/⠙? 01:24/.test(text), '스피너+MM:SS 조합 노출');

  const noElapsed = renderFrame({ ...state, liveWorkers: state.liveWorkers.map((c) => ({ ...c, elapsedSec: undefined })) }, 148, 43).toPlainString();
  assert.ok(noElapsed.includes(' RUN'), 'elapsedSec 미지정 → 기존 RUN 폴백 유지');
  assert.ok(!noElapsed.includes('01:24'), '미지정 카드에는 MM:SS 미노출');

  // (c) 완료 카드 — 동결 경과가 ✓ 완료 · MM:SS 로 표시
  const doneState = createInitialState('watch');
  doneState.swarmActive = 0;
  doneState.liveWorkers = [
    { name: 'wD', model: 'pi:glm-5.3', progress: 100, description: '완료됨', status: 'done', elapsedSec: 84 },
  ];
  const doneText = renderFrame(doneState, 148, 43).toPlainString();
  assert.ok(doneText.includes('✓ 완료 · 01:24'), '완료 카드 동결 경과 표기');

  // (d) 침착 대기 — 실행 워커 0이면 elapsed 도입 후에도 프레임 동일
  const calm = createInitialState('watch');
  calm.phase = '대기 중';
  calm.liveWorkers = [];
  const c1 = renderFrame({ ...calm, simTime: 1.0 }, 148, 43).toPlainString();
  const c2 = renderFrame({ ...calm, simTime: 2.7 }, 148, 43).toPlainString();
  assert.equal(c1, c2, '0 실행 워커 → 침착 프레임 불변');
});

test('17. 라이브 동기 카드 모션 게이트 — watch 폴백 cards(자리표)는 정지 유지', () => {
  // 라이브 목록 미정(liveWorkers=undefined, 명시 트랜스크립트 모드) → 폴백 cards가
  // running 상태여도 모션 없음. 라이브 목록이 '빈 배열'이면 정직한 빈 상태 박스 경로.
  const state = createInitialState('watch');
  state.phase = '완료';
  state.neonState = 'pass';
  state.liveWorkers = undefined;
  state.swarmActive = 0;
  state.cards = state.cards.map((c, i) =>
    i === 1 ? { ...c, status: 'running' as const, progress: 0 } : c
  );
  const f1 = renderFrame({ ...state, simTime: 1.0 }, 148, 43).toPlainString();
  const f2 = renderFrame({ ...state, simTime: 2.7 }, 148, 43).toPlainString();
  assert.equal(f1, f2, '라이브 워커 0명 → 폴백 running 카드여도 프레임 고정');
  assert.ok(f1.includes('◉ 실행 중'), '폴백 running 카드는 정적 ◉ 실행 중 (스피너 아님)');
  assert.ok(!f1.includes(' RUN'), '라이브 부재 활성 바(RUN) 미노출');
});

// ---------------------------------------------------------------------------
// 최상위 활성 AI 에이전트 세션 관측 확장 (w-top-level-sessions)

test('18. isActiveTopLevelSession / isObservableTerminal — 최상위 working AI 세션 관측', () => {
  // 긍정 — 워커 규약 밖 최상위 working 세션도 관측된다
  for (const agent of ['antigravity', 'pi', 'claude', 'codex', 'devin', 'gemini', 'agy']) {
    const t = { address: 't155', agent, name: `paperwork-${agent}`, state: 'live', status: 'working' };
    assert.equal(isActiveTopLevelSession(t), true, agent);
    assert.equal(isObservableTerminal(t), true, agent);
  }
  // sample-bot pi — 워커가 아니어도 관측
  const pi = { address: 't1', agent: 'pi', name: 'sample-bot', state: 'live', status: 'working' };
  assert.equal(isWorkerTerminal(pi), false);
  assert.equal(isObservableTerminal(pi), true);
  // 기존 워커 판정 불변 — 관측 확장이 isWorkerTerminal을 바꾸지 않는다
  assert.equal(isObservableTerminal({ address: 'a', agent: 'pi', name: 'w-x', state: 'live' }), true);

  // status — working/idle/done 모두 관측(리드 배지 유지), 비어 있으면 불가
  for (const status of ['working', 'idle', 'done']) {
    assert.equal(isActiveTopLevelSession({ address: 't', agent: 'antigravity', name: 's', state: 'live', status }), true, status);
    assert.equal(isActiveTopLevelSession({ address: 't', agent: 'pi', name: 's', state: 'live', status }), true, status);
  }
  for (const status of [undefined, '', 'paused']) {
    assert.equal(isActiveTopLevelSession({ address: 't', agent: 'antigravity', name: 's', state: 'live', status }), false, String(status));
  }
  // state 불일치 · parent 존재
  assert.equal(isActiveTopLevelSession({ address: 't', agent: 'pi', name: 's', state: 'done', status: 'working' }), false);
  assert.equal(isActiveTopLevelSession({ address: 't', agent: 'pi', name: 's', state: 'live', status: 'working', parent: 'lead' }), false);
  // 셸·런타임·모니터·GUI 제외
  for (const agent of ['zsh', 'bash', 'sh', 'node', 'python3', 'powershell.exe', 'dgate-gui']) {
    assert.equal(isActiveTopLevelSession({ address: 't', agent, name: 's', state: 'live', status: 'working' }), false, agent);
  }
  for (const name of ['dg-monitor', 'dg-monitor-x', 'mon-x', 'dgate-gui-main']) {
    assert.equal(isActiveTopLevelSession({ address: 't', agent: 'antigravity', name, state: 'live', status: 'working' }), false, name);
    assert.equal(isObservableTerminal({ address: 't', agent: 'antigravity', name, state: 'live', status: 'working' }), false, name);
  }
});

test('18.5 최상위 세션 Lead 정규화 — 이름·shortModel 폴백', () => {
  // 이름·slot·shortModel — '[sample-ops] lead · antigravity' 카드용
  const w = normalizeTopLevelWorker(
    makeWorker({ slot: 'coder', shortModel: 'custom', badge: 'custom (실행 중)', modelName: 'custom', name: 't155' }),
    { address: 't155', agent: 'antigravity', name: 'sample-ops', state: 'live', status: 'working' }
  );
  assert.equal(w.slot, 'lead');
  assert.equal(w.name, 'sample-ops');
  assert.equal(w.shortModel, 'antigravity');
  assert.equal(w.badge, 'antigravity (실행 중)');
  assert.equal(w.modelName, 'antigravity');
  // 이름 없으면 'lead'
  const w2 = normalizeTopLevelWorker(
    makeWorker({ name: 't156', shortModel: 'pi', modelName: 'pi' }),
    { address: 't156', agent: 'pi', state: 'live', status: 'working' }
  );
  assert.equal(w2.slot, 'lead');
  assert.equal(w2.name, 'lead');
  assert.equal(w2.shortModel, 'pi');
});

test('18.9 syncer — 최상위 working/idle/done AI 세션 Lead 관측·배지 안정, 무상태·셸·모니터·GUI 제외', async () => {
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-toplevel-')));
  const env = isolateRosterEnv(tmp);
  const rosterPath = path.join(tmp, 'roster.json');
  process.env.HERDR_ROSTER_PATH = rosterPath;
  writeTempRoster(rosterPath, 't-top', 'claude', 'claude-sonnet-4-6');
  const repoDir = path.join(tmp, 'my-repo');
  fs.mkdirSync(repoDir, { recursive: true });

  const makeLs = (t155Status: string) =>
    JSON.stringify({
      terminals: [
        { address: 't155', agent: 'antigravity', name: 'sample-ops', state: 'live', status: t155Status, cwd: repoDir },
        { address: 't156', agent: 'pi', name: 'sample-bot', state: 'live', status: 'working', cwd: repoDir },
        { address: 't157', agent: 'antigravity', name: 'idle-session', state: 'live', status: 'idle', cwd: repoDir },
        { address: 't158', agent: 'antigravity', name: 'done-session', state: 'live', status: 'done', cwd: repoDir },
        { address: 't159', agent: 'antigravity', name: 'no-status-session', state: 'live', cwd: repoDir },
        { address: 't160', agent: 'zsh', name: 'shell', state: 'live', status: 'working', cwd: repoDir },
        { address: 't161', agent: 'python3', name: 'py', state: 'live', status: 'working', cwd: repoDir },
        { address: 't162', agent: 'node', name: 'dg-monitor', state: 'live', status: 'working', cwd: repoDir },
        { address: 't163', agent: 'node', name: 'dgate-gui-main', state: 'live', status: 'working', cwd: repoDir },
      ],
    });
  let ls = makeLs('working');
  const updates: MergedLiveRoster[] = [];
  const syncer = createLiveRosterSyncer({
    repoDir: tmp,
    repoFilterDir: null,
    getWatchedLead: () => null,
    onUpdate: (m) => updates.push(m),
    intervalMs: 25,
    execRunner: async (_file, args) => {
      if (args[0] === 'ls') return ls;
      if (args[0] === 'get') {
        return JSON.stringify({ address: args[1]!, agent: 'antigravity', argv: ['antigravity'] });
      }
      return '[hc] ok';
    },
  });
  try {
    await waitFor(() => updates.length > 0);
    const m = updates.at(-1)!;
    assert.equal(m.workers.length, 4, 'working·idle·done 최상위 AI 세션 관측');
    const byAddr = new Map(m.workers.map((w) => [w.address, w]));
    const ant = byAddr.get('t155')!;
    assert.equal(ant.slot, 'lead');
    assert.equal(ant.name, 'sample-ops');
    assert.equal(ant.shortModel, 'antigravity');
    const pi = byAddr.get('t156')!;
    assert.equal(pi.slot, 'lead');
    assert.equal(pi.name, 'sample-bot');
    assert.equal(pi.shortModel, 'pi');
    // idle·done 최상위 AI 세션도 slot=lead로 관측(세션이 살아 있는 동안 배지 유지)
    for (const addr of ['t157', 't158']) {
      const w = byAddr.get(addr)!;
      assert.equal(w.slot, 'lead', `${addr} slot=lead`);
    }
    for (const addr of ['t159', 't160', 't161', 't162', 't163']) {
      assert.equal(byAddr.has(addr), false, `${addr} 미관측`);
    }
    // 라이브 Lead 배지 안정 — working → idle 전환에도 roster.json(pi:glm-5.3)으로 깜빡이지 않는다
    assert.equal(m.labels.lead, 'antigravity');
    assert.ok(m.leadModelFlag.includes('antigravity'), `leadModelFlag=${m.leadModelFlag}`);
    ls = makeLs('idle');
    await waitFor(() => updates.length > 1 && updates.at(-1)!.workers.some((w) => w.address === 't155' && w.status === 'idle'));
    const m2 = updates.at(-1)!;
    assert.equal(m2.labels.lead, 'antigravity', 'idle 전환 후에도 Lead 라벨 유지');
    assert.ok(m2.leadModelFlag.includes('antigravity'), `idle leadModelFlag=${m2.leadModelFlag}`);
    // 라이브 Lead 세션이 0개가 되면 roster.json 대기 배지로 원복
    ls = JSON.stringify({ terminals: [] });
    await waitFor(() => updates.length > 2 && updates.at(-1)!.workers.length === 0);
    const m3 = updates.at(-1)!;
    assert.notEqual(m3.labels.lead, 'antigravity', '리드 소멸 시 roster.json 원복');
  } finally {
    syncer.stop();
    env.restore();
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

// ---------- TUI 세션 스코프 기본값 (w-tui-session-scope) ----------

test('19. resolveTuiScope — 사이드 셸 HC_TERMINAL_ID 무시·기본 cwd 레포 스코프·--session·--all', () => {
  const cwd = path.join('/tmp', 'Gemini_trick');
  const envOther: NodeJS.ProcessEnv = {};
  // 사이드 빈 zsh 탭에 herdr가 주입하는 HC_TERMINAL_ID(t17x)는 스코프를 좁히지 않는다.
  const envSession: NodeJS.ProcessEnv = { HC_TERMINAL_ID: 't17x' };

  // ① 기본(+HC_TERMINAL_ID 있어도) — 현재 cwd 레포 스코프: 레포 전체 Lead·워커 노출
  const s1 = resolveTuiScope({}, envSession, cwd);
  assert.equal(s1.kind, 'repo');
  assert.equal(s1.sessionId, null);
  assert.equal(s1.repoFilterDir, path.resolve(cwd));
  assert.equal(s1.scopeLabel, 'Gemini_trick');

  // ② 기본 + HC_TERMINAL_ID 부재 — 현재 cwd 레포 스코프
  const s2 = resolveTuiScope({}, envOther, cwd);
  assert.equal(s2.kind, 'repo');
  assert.equal(s2.sessionId, null);
  assert.equal(s2.repoFilterDir, path.resolve(cwd));
  assert.equal(s2.scopeLabel, 'Gemini_trick');

  // ③ --all — 전역 (라벨·필터 없음)
  const s3 = resolveTuiScope({ all: true }, envSession, cwd); // env 무시 우선순위
  assert.deepEqual(s3, { kind: 'all', repoFilterDir: null, sessionId: null, scopeLabel: null });

  // ④ --repo <dir> — 해당 레포 (HC_TERMINAL_ID 있어도 --repo 우선은 아님 — --all 다음, env 전)
  const s4 = resolveTuiScope({ repoDir: path.join('rel', 'my-repo') }, envOther, cwd);
  assert.equal(s4.kind, 'repo');
  assert.equal(s4.repoFilterDir, path.resolve(path.join('rel', 'my-repo')));
  assert.equal(s4.scopeLabel, 'my-repo');

  // ⑤ --session <id> — 세션 스코프 (+ --repo 병행 시 레포 필터도 유지)
  const s5 = resolveTuiScope({ sessionId: 't155' }, envOther, cwd);
  assert.equal(s5.kind, 'session');
  assert.equal(s5.sessionId, 't155');
  assert.equal(s5.repoFilterDir, null);
  assert.equal(s5.scopeLabel, 'session=t155');
  const s5b = resolveTuiScope({ sessionId: 't155', repoDir: '/x/my-repo' }, envOther, cwd);
  assert.equal(s5b.repoFilterDir, path.resolve('/x/my-repo'));
});

test('20. matchesSessionScope — 같은 레포 안 두 세션(t155/t182) 자식 워커 격리', () => {
  const t155 = { address: 't155', agent: 'pi', state: 'live', status: 'working' };
  const w1 = { address: 'w-1', agent: 'pi', name: 'w-coder1', parent: 't155', state: 'live' };
  const t182 = { address: 't182', agent: 'pi', state: 'live', status: 'working' };
  const w2 = { address: 'w-2', agent: 'claude', name: 'w-coder2', parent: 't182', state: 'live' };

  // 스코프 미지정 — 전역 (기존 동작 100% 불변)
  assert.equal(matchesSessionScope(t155, undefined), true);
  assert.equal(matchesSessionScope(w2, undefined), true);

  // t155 스코프 — t155 본인 + 자식 w-1만, t182/w-2는 제외
  assert.equal(matchesSessionScope(t155, 't155'), true);
  assert.equal(matchesSessionScope(w1, 't155'), true);
  assert.equal(matchesSessionScope(t182, 't155'), false);
  assert.equal(matchesSessionScope(w2, 't155'), false);

  // t182 스코프 — 반대 격리
  assert.equal(matchesSessionScope(t182, 't182'), true);
  assert.equal(matchesSessionScope(w2, 't182'), true);
  assert.equal(matchesSessionScope(t155, 't182'), false);
  assert.equal(matchesSessionScope(w1, 't182'), false);
});

test('21. createLiveRosterSyncer sessionId — 같은 레포 내 타 세션 워커 필터, 미지정 시 전부', async () => {
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-sess-')));
  const env = isolateRosterEnv(tmp);
  const rosterPath = path.join(tmp, 'roster.json');
  process.env.HERDR_ROSTER_PATH = rosterPath;
  writeTempRoster(rosterPath, 't-sess-prof', 'claude', 'claude-sonnet-4-6');

  // 같은 레포(cwd 동일) 안에 t155+w-1, t182+w-2 두 세션
  const repoDir = path.join(tmp, 'my-repo');
  fs.mkdirSync(repoDir, { recursive: true });
  const lsJson = JSON.stringify({
    terminals: [
      { address: 't155', agent: 'pi', state: 'live', status: 'working', cwd: repoDir },
      { address: 'w-1', agent: 'pi', name: 'w-coder1', parent: 't155', state: 'live', status: 'working', cwd: repoDir },
      { address: 't182', agent: 'pi', state: 'live', status: 'working', cwd: repoDir },
      { address: 'w-2', agent: 'claude', name: 'w-coder2', parent: 't182', state: 'live', status: 'working', cwd: repoDir },
    ],
  });

  const makeRunner = (): Parameters<typeof createLiveRosterSyncer>[0]['execRunner'] =>
    async (_file, args) => {
      if (args[0] === 'ls') return lsJson;
      if (args[0] === 'get') return JSON.stringify({});
      return '';
    };

  const updates: MergedLiveRoster[] = [];
  const syncer = createLiveRosterSyncer({
    repoDir: tmp,
    repoFilterDir: null,
    sessionId: 't155',
    getWatchedLead: () => null,
    onUpdate: (m) => updates.push(m),
    intervalMs: 25,
    execRunner: makeRunner(),
  });
  try {
    await waitFor(() => updates.length >= 1 && updates[updates.length - 1]!.workers.length >= 2);
    const addrs = updates[updates.length - 1]!.workers.map((w) => w.address).sort();
    assert.deepEqual(addrs, ['t155', 'w-1'], '같은 레포라도 t155 세션만 관측');
  } finally {
    syncer.stop();
  }

  // sessionId 미지정(전역/--all) — 같은 조건에서 4개 전부 관측
  const updatesAll: MergedLiveRoster[] = [];
  const syncerAll = createLiveRosterSyncer({
    repoDir: tmp,
    repoFilterDir: null,
    getWatchedLead: () => null,
    onUpdate: (m) => updatesAll.push(m),
    intervalMs: 25,
    execRunner: makeRunner(),
  });
  try {
    await waitFor(() => updatesAll.length >= 1 && updatesAll[updatesAll.length - 1]!.workers.length >= 4);
    const addrs = updatesAll[updatesAll.length - 1]!.workers.map((w) => w.address).sort();
    assert.deepEqual(addrs, ['t155', 't182', 'w-1', 'w-2'], '세션 필터 없으면 전부 관측');
  } finally {
    syncerAll.stop();
    env.restore();
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

// ---- TUI 키 처리(applyKeyInput): watch 모드 입력 갇힘 방지·q/Q/ㅂ 종료·Space 일시정지 ----
import { applyKeyInput, type KeyHandlerDeps } from '../src/cli.ts';
import type { KeyEvent } from '../src/core/terminal.ts';
import type { AppState } from '../src/types.ts';

function makeKeyDeps(): { deps: KeyHandlerDeps; quits: { count: number }; prompts: string[] } {
  const quits = { count: 0 };
  const prompts: string[] = [];
  const deps: KeyHandlerDeps = {
    quitApp: () => { quits.count += 1; },
    executePrompt: (s) => prompts.push(s),
    filteredLogCount: () => 0,
    layoutKind: () => 'full',
    seekTo: () => {},
    filterShortcut: () => {},
  };
  return { deps, quits, prompts };
}

const char = (value: string): KeyEvent => ({ kind: 'char', value });
const tab = (): KeyEvent => ({ kind: 'tab', shift: false });

test('watch 모드에서 패널 전체 Tab 순환 후 q/Q/ㅂ이 항상 종료를 호출한다', () => {
  const panels = 6; // FOCUS_ORDER: advisor, main, neon, decision, swarm, logs
  for (const q of ['q', 'Q', 'ㅂ']) {
    for (let tabs = 0; tabs < panels; tabs += 1) {
      const state = createInitialState('watch');
      const { deps, quits } = makeKeyDeps();
      for (let i = 0; i < tabs; i += 1) applyKeyInput(tab(), state, deps);
      applyKeyInput(char(q), state, deps);
      assert.equal(quits.count, 1, `Tab x${tabs} 후 ${q}는 즉시 종료`);
      assert.equal(state.inputActive, false);
    }
  }
});

test('watch 모드에서 Tab→main→Enter는 inputActive에 갇히지 않고 q가 바로 종료한다', () => {
  const state = createInitialState('watch');
  const { deps, quits } = makeKeyDeps();
  applyKeyInput(tab(), state, deps); // main -> neon
  applyKeyInput({ kind: 'tab', shift: true }, state, deps); // neon -> main
  assert.equal(state.focus, 'main');
  applyKeyInput({ kind: 'enter' }, state, deps);
  assert.equal(state.inputActive, false, '읽기전용 모드 Enter는 입력 모드 진입 금지');
  applyKeyInput(char('q'), state, deps);
  assert.equal(quits.count, 1);
  // latestResponse가 있으면 response 모달이 열리고 ㅂ으로 닫힌다
  const state2 = createInitialState('watch');
  state2.latestResponse = '최신 응답';
  const d2 = makeKeyDeps();
  applyKeyInput({ kind: 'enter' }, state2, d2.deps);
  assert.equal(state2.modal, 'response');
  applyKeyInput(char('ㅂ'), state2, d2.deps);
  assert.equal(state2.modal, 'none');
});

test('watch 모드에서 i는 입력 모드 진입이 차단되고, / 진입 후 Tab·Esc로 탈출되며 q가 종료한다', () => {
  const state = createInitialState('watch');
  const { deps, quits } = makeKeyDeps();
  applyKeyInput(char('i'), state, deps);
  assert.equal(state.inputActive, false, '읽기전용 모드에서 i 입력 모드 진입 금지');
  applyKeyInput(char('/'), state, deps);
  assert.equal(state.inputActive, true);
  applyKeyInput(tab(), state, deps);
  assert.equal(state.inputActive, false, 'Tab으로 입력 모드 탈출');
  applyKeyInput(char('q'), state, deps);
  assert.equal(quits.count, 1);
  // Esc 탈출 경로
  const state2 = createInitialState('watch');
  const d2 = makeKeyDeps();
  applyKeyInput(char('/'), state2, d2.deps);
  applyKeyInput({ kind: 'escape' }, state2, d2.deps);
  assert.equal(state2.inputActive, false);
  applyKeyInput(char('Q'), state2, d2.deps);
  assert.equal(d2.quits.count, 1);
});

test('watch 모드에서 Space가 state.paused를 true <-> false 로 토글한다', () => {
  const state: AppState = createInitialState('watch');
  const { deps } = makeKeyDeps();
  assert.equal(state.paused, false);
  applyKeyInput(char(' '), state, deps);
  assert.equal(state.paused, true, 'Space 1회: 일시정지');
  applyKeyInput(char(' '), state, deps);
  assert.equal(state.paused, false, 'Space 2회: 재개');
});

test('computeLiveSessionCounts — 활성 세션만 역할별로 카운트한다(GPUI 계약)', async () => {
  const { computeLiveSessionCounts } = await import('../src/cli.ts');
  // 0명 → 0/0/0/0
  assert.deepEqual(computeLiveSessionCounts([]), { lead: 0, workers: 0, verifiers: 0, advisors: 0 });
  // 서브워커 2명(explore+coder) → 암묵 리드 1 + 워커 2
  assert.deepEqual(
    computeLiveSessionCounts([
      makeWorker({ slot: 'explore', address: 'e1' }),
      makeWorker({ slot: 'coder', address: 'c1' }),
    ]),
    { lead: 1, workers: 2, verifiers: 0, advisors: 0 }
  );
  // 명시 리드 2 + 검증 1 + 자문 1 + 코더 1 → 2/1/1/1
  assert.deepEqual(
    computeLiveSessionCounts([
      makeWorker({ slot: 'lead', address: 'l1' }),
      makeWorker({ slot: 'lead', address: 'l2' }),
      makeWorker({ slot: 'verifier', address: 'v1' }),
      makeWorker({ slot: 'advisor', address: 'a1' }),
      makeWorker({ slot: 'coder', address: 'c2' }),
    ]),
    { lead: 2, workers: 1, verifiers: 1, advisors: 1 }
  );
  // done 워커는 제외
  assert.deepEqual(
    computeLiveSessionCounts([
      makeWorker({ slot: 'coder', address: 'c3', status: 'done' }),
      makeWorker({ slot: 'lead', address: 'l3', status: 'done' }),
    ]),
    { lead: 0, workers: 0, verifiers: 0, advisors: 0 }
  );
});

test('watch 헤더 — liveSessionCounts가 있으면 라이브 배지가 트랜스크립트 카운터를 대체한다', () => {
  const state: AppState = createInitialState('watch');
  state.argonBuilds = 217;
  state.neonVerified = 325;
  state.carbonCalls = 534;
  state.liveSessionCounts = { lead: 1, workers: 2, verifiers: 0, advisors: 0 };
  const header = renderFrame(state, 148, 43)
    .toPlainString()
    .split('\n')
    .slice(0, 2)
    .join('\n');
  assert.ok(header.includes('LEAD [1]'), `LEAD [1] 없음: ${header}`);
  assert.ok(header.includes('WORKERS [2]'), `WORKERS [2] 없음: ${header}`);
  assert.ok(header.includes('VERIFIES [0]'), `VERIFIES [0] 없음: ${header}`);
  assert.ok(header.includes('ADVISOR [0]'), `ADVISOR [0] 없음: ${header}`);
  assert.ok(!header.includes('217'), `헤더에 217이 남음: ${header}`);
  assert.ok(!header.includes('325'), `헤더에 325가 남음: ${header}`);
  assert.ok(!header.includes('534'), `헤더에 534가 남음: ${header}`);
});

test('liveSessionCounts 미설정 시 기존 트랜스크립트 카운터 배지가 유지된다', () => {
  const state: AppState = createInitialState('watch');
  state.argonBuilds = 217;
  state.neonVerified = 325;
  state.carbonCalls = 534;
  state.liveSessionCounts = undefined;
  const header = renderFrame(state, 148, 43)
    .toPlainString()
    .split('\n')
    .slice(0, 2)
    .join('\n');
  assert.ok(header.includes('LEAD BUILDS [217]'), `기존 배지 없음: ${header}`);
});

test('filterSubordinateWorkers — Workers 카드에는 explore/coder만 남는다(GPUI 역할 파티션)', async () => {
  const { filterSubordinateWorkers } = await import('../src/cli.ts');
  assert.deepEqual(filterSubordinateWorkers([]), []);
  const workers = [
    makeWorker({ slot: 'lead', address: 't165' }),
    makeWorker({ slot: 'verifier', address: 'v1' }),
    makeWorker({ slot: 'advisor', address: 'a1' }),
    makeWorker({ slot: 'explore', address: 'e1' }),
    makeWorker({ slot: 'coder', address: 'c1' }),
  ];
  const filtered = filterSubordinateWorkers(workers);
  assert.deepEqual(
    filtered.map((w) => w.address),
    ['e1', 'c1'],
    'lead/verifier/advisor는 배제되고 explore/coder만 유지된다'
  );
  assert.ok(filtered.every((w) => w.slot === 'explore' || w.slot === 'coder'));
});

test('liveRosterStateSignatureOf — Decision Gate 수치(routes·sharp/split)가 서명에 들어가 DB만 바뀐 틱도 재렌더된다', async () => {
  const { liveRosterStateSignatureOf } = await import('../src/cli.ts');
  const a = createInitialState('watch');
  const b = createInitialState('watch');
  assert.equal(liveRosterStateSignatureOf(a), liveRosterStateSignatureOf(b), '동일 상태는 같은 서명');

  // 매 틱 syncRoutesFromSsot는 routes를 새 배열로 교체한다 — 내용이 같으면 서명도 같아야 한다(불필요한 재렌더 없음)
  b.routes = b.routes.map((r) => ({ ...r }));
  assert.equal(liveRosterStateSignatureOf(a), liveRosterStateSignatureOf(b), '내용 동일한 새 배열은 같은 서명');

  // DB의 p 값만 바뀐 경우(리드·워커 전부 대기 중 → 모션 루프가 안 도는 구간) — 서명이 달라져야 재렌더된다
  b.routes = b.routes.map((r, i) => (i === 0 ? { ...r, p: 0.42 } : r));
  assert.notEqual(liveRosterStateSignatureOf(a), liveRosterStateSignatureOf(b), 'routes 변화는 서명 변화');

  const c = createInitialState('watch');
  c.splitCount = c.splitCount + 1;
  c.sharpCount = c.sharpCount - 1;
  assert.notEqual(liveRosterStateSignatureOf(a), liveRosterStateSignatureOf(c), '카운트 변화도 서명 변화');

  // `forks N`(totalForks)도 매 틱 DB에서 다시 읽히므로 서명에 들어가야 대기 중 화면도 재렌더된다
  const d = createInitialState('watch');
  d.totalForks = d.totalForks + 7;
  assert.notEqual(liveRosterStateSignatureOf(a), liveRosterStateSignatureOf(d), 'totalForks 변화는 서명 변화');
});

test('resolveTelemetryScopeDir — 틱 동기화와 시작 로드가 같은 스코프: repo > watch-dir > cwd', async () => {
  const { resolveTelemetryScopeDir } = await import('../src/cli.ts');
  // `--repo <다른 저장소>`로 띄운 화면: 틱마다 cwd 기준으로 튀면 안 된다(과거 버그)
  assert.equal(
    resolveTelemetryScopeDir({ repoFilterDir: '/w/other-repo', watchDir: '/brain', cwd: '/w/here' }),
    '/w/other-repo'
  );
  assert.equal(resolveTelemetryScopeDir({ repoFilterDir: null, watchDir: '/brain', cwd: '/w/here' }), '/brain');
  assert.equal(resolveTelemetryScopeDir({ repoFilterDir: null, watchDir: null, cwd: '/w/here' }), '/w/here');
});

test('readTelemetrySnapshot.forkCount — 프로젝트 범위 fork 수를 DB에서 읽고 syncRoutesFromSsot가 totalForks를 맞춘다', async () => {
  const { DatabaseSync } = await import('node:sqlite');
  const { openDb, resolveProjectIdentity } = await import('../src/decision/db.ts');
  const { readTelemetrySnapshot } = await import('../src/decision/telemetry.ts');
  const { syncRoutesFromSsot } = await import('../src/backend/agyStreamMapper.ts');

  const base = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-forks-')));
  const dbPath = path.join(base, 'decision.db');
  const projA = path.join(base, 'proj-a');
  const projB = path.join(base, 'proj-b');
  const projNone = path.join(base, 'proj-none');
  fs.mkdirSync(projA);
  fs.mkdirSync(projB);
  fs.mkdirSync(projNone);
  const prevDbEnv = process.env.DGATE_DB_PATH;
  try {
    openDb(dbPath).close(); // v2 스키마 생성(forks 테이블 포함)
    const idA = resolveProjectIdentity(projA).projectId;
    const idB = resolveProjectIdentity(projB).projectId;
    assert.notEqual(idA, idB, '두 임시 프로젝트는 서로 다른 project_id');

    const db = new DatabaseSync(dbPath);
    try {
      const ins = db.prepare(
        `INSERT INTO forks (fork_id, project_id, project_label, route, tool_class, decision, p_at_gate, basis_at_gate, status, created_at_ms, last_touch_ms)
         VALUES (?, ?, ?, 'file_select', 'file_edit', 'sharp', 0.9, 'prior', 'open', 1, 1)`
      );
      for (const [pid, n] of [[idA, 3], [idB, 1]] as const) {
        for (let i = 0; i < n; i++) ins.run(`fk_${pid}_${i}`, pid, 'label');
      }
    } finally {
      db.close();
    }

    // C1/C3: 각 프로젝트는 자기 fork만 센다 — 전역 합계(4)가 아니다
    const snapA = readTelemetrySnapshot(dbPath, projA);
    assert.equal(snapA.live, true);
    assert.equal(snapA.forkCount, 3, 'proj-a는 3건');
    assert.equal(readTelemetrySnapshot(dbPath, projB).forkCount, 1, 'proj-b는 1건');
    assert.equal(readTelemetrySnapshot(dbPath, projNone).forkCount, 0, '기록 없는 프로젝트는 0');

    // C5: DB 파일 없음 — 생성하지 않고 조용히 폴백(live=false, forkCount 0)
    const missing = path.join(base, 'missing', 'decision.db');
    const snapMissing = readTelemetrySnapshot(missing, projA);
    assert.equal(snapMissing.live, false);
    assert.equal(snapMissing.forkCount, 0);
    assert.equal(fs.existsSync(missing), false, 'readOnly 스냅숏이 DB를 만들지 않는다');

    // C1(화면 연결): 이벤트 관찰이 없어도 동기화 한 번에 totalForks가 DB 수와 같아진다
    process.env.DGATE_DB_PATH = dbPath;
    const state = createInitialState('watch');
    assert.equal(state.totalForks, 0, '초기값은 0');
    syncRoutesFromSsot(state, projA);
    assert.equal(state.totalForks, 3, 'DB 기록 수로 맞춰진다');

    // C5(폴백 유지): DB 미연결이면 기존 이벤트 카운터를 덮어쓰지 않는다
    process.env.DGATE_DB_PATH = missing;
    state.totalForks = 42;
    syncRoutesFromSsot(state, projA);
    assert.equal(state.totalForks, 42, 'live=false면 이벤트 카운터 유지');
  } finally {
    if (prevDbEnv === undefined) delete process.env.DGATE_DB_PATH;
    else process.env.DGATE_DB_PATH = prevDbEnv;
    fs.rmSync(base, { recursive: true, force: true });
  }
});

// ── w-tui-truthful-ssot: 기본 watch 모드의 전역 트랜스크립트 자동 attach 금지 ──
// 인자 없는 `--watch`는 어떤 transcript.jsonl도 자동으로 붙이지 않아야 한다
// (다른 프로젝트의 전역 트랜스크립트가 새어 들어오는 것을 원천 차단).
import { shouldAutoAttachTranscript } from '../src/cli.ts';

test('plain --watch (no file, no dir) never auto-attaches a transcript', () => {
  assert.equal(
    shouldAutoAttachTranscript({ filePath: null, watchDir: null }),
    false,
    '인자 없는 --watch는 자동 attach 대상이 아니다 (DB+hc SSOT만)'
  );
});

test('explicit --watch <file.jsonl> auto-attaches the given transcript', () => {
  assert.equal(
    shouldAutoAttachTranscript({ filePath: '/path/to/t.jsonl', watchDir: null }),
    true
  );
});

test('explicit --watch-dir <dir> auto-attaches within the scoped dir', () => {
  assert.equal(
    shouldAutoAttachTranscript({ filePath: null, watchDir: '/path/to/dir' }),
    true
  );
});

// ---------------------------------------------------------------------------
// 태스크 진행률(taskProgress) — 마크다운 체크박스 실측

import { parseMarkdownCheckboxes, readRepoTaskProgress } from '../src/backend/taskProgress.ts';

test('taskProgress: parseMarkdownCheckboxes counts checkboxes and ignores fenced blocks', () => {
  const md = [
    '# 계획',
    '- [x] 완료 항목',
    '* [X] 대문자 완료',
    '+ [ ] 미완료',
    '- [ ] 다른 미완료',
    '```',
    '- [x] 펜스 내부 — 무시',
    '- [ ] 펜스 내부 미완료 — 무시',
    '```',
    '~~~',
    '* [x] 물결 펜스 — 무시',
    '~~~',
    '일반 텍스트 [x] 체크박스 아님',
  ].join('\n');
  const { done, total } = parseMarkdownCheckboxes(md);
  assert.equal(done, 2);
  assert.equal(total, 4);

  // 빈 문자열/체크박스 없음
  assert.deepEqual(parseMarkdownCheckboxes(''), { done: 0, total: 0 });
  assert.deepEqual(parseMarkdownCheckboxes('- 일반 불릿'), { done: 0, total: 0 });
});

test('taskProgress: readRepoTaskProgress priority order — root files first', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'tp-root-'));
  try {
    // 낮은 우선순위(todo/)만 있을 때 — todo 파일 사용
    fs.mkdirSync(path.join(tmp, 'todo'));
    fs.writeFileSync(path.join(tmp, 'todo', 'sprint.md'), '- [x] a\n- [ ] b\n');
    const fromSub = readRepoTaskProgress(tmp);
    assert.ok(fromSub);
    assert.equal(fromSub.sourceName, 'todo/sprint.md');
    assert.equal(fromSub.done, 1);
    assert.equal(fromSub.total, 2);
    assert.equal(fromSub.pct, 50);

    // 루트 TODO.md 추가 — 루트가 우선
    fs.writeFileSync(path.join(tmp, 'TODO.md'), '- [x] a\n- [x] b\n- [ ] c\n');
    const fromRoot = readRepoTaskProgress(tmp);
    assert.ok(fromRoot);
    assert.equal(fromRoot.sourceName, 'TODO.md');
    assert.equal(fromRoot.done, 2);
    assert.equal(fromRoot.total, 3);
    assert.equal(fromRoot.pct, 66);

    // pct 상한 100
    fs.writeFileSync(path.join(tmp, 'TODO.md'), '- [x] a\n- [x] b\n');
    assert.equal(readRepoTaskProgress(tmp)?.pct, 100);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('taskProgress: readRepoTaskProgress newest mtime in todo/ dir', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'tp-mtime-'));
  try {
    fs.mkdirSync(path.join(tmp, 'todo'));
    const oldF = path.join(tmp, 'todo', 'old.md');
    const newF = path.join(tmp, 'todo', 'new.md');
    fs.writeFileSync(oldF, '- [x] old\n');
    fs.writeFileSync(newF, '- [ ] new\n');
    const past = Date.now() / 1000 - 3600;
    fs.utimesSync(oldF, past, past);
    const tp = readRepoTaskProgress(tmp);
    assert.ok(tp);
    assert.equal(tp.sourceName, 'todo/new.md');
    assert.equal(tp.done, 0);
    assert.equal(tp.total, 1);
    assert.equal(tp.pct, 0);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('taskProgress: readRepoTaskProgress empty dir -> null (no fake progress)', () => {
  const tmp = fs.mkdtempSync(path.join(os.tmpdir(), 'tp-empty-'));
  try {
    assert.equal(readRepoTaskProgress(tmp), null);
    // 체크박스 0개 파일만 있어도 null
    fs.writeFileSync(path.join(tmp, 'TODO.md'), '# 제목만\n');
    assert.equal(readRepoTaskProgress(tmp), null);
    // 읽기 전용 검증 — 대상 파일이 생성되지 않았음을 확인
    assert.equal(fs.existsSync(path.join(tmp, 'todo')), false);
  } finally {
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('taskProgress: renderFrame shows real progress line only when taskProgress is set', () => {
  const withTp = createInitialState('watch');
  withTp.taskProgress = { sourceName: 'TODO.md', done: 3, total: 5, pct: 60 };
  const text = renderFrame(withTp, 148, 43).toPlainString();
  assert.ok(text.includes('태스크 3/5 (60%) · TODO.md'), 'real progress line rendered');

  const nullTp = createInitialState('watch');
  nullTp.taskProgress = null;
  const nullText = renderFrame(nullTp, 148, 43).toPlainString();
  assert.ok(!nullText.includes('태스크 3/5'), 'no fake progress when null');

  const undefTp = createInitialState('watch');
  const undefText = renderFrame(undefTp, 148, 43).toPlainString();
  assert.ok(!undefText.includes('태스크'), 'no progress line when undefined');
});

test('watch + liveWorkers=[] — 정직한 단일 빈 상태 박스(자리표 3카드 없음, 침착 정지 프레임)', () => {
  const base = createInitialState('watch');
  base.liveWorkers = [];
  // 순수 DB+hc 관제 모드(cli.ts)의 실제 초기 상태 — 침착 대기(phase·스피너 정지)
  base.phase = '대기 중';
  base.neonState = 'idle';
  base.advisorState = '대기 중';
  base.activeTrigger = -1;
  base.simTime = 1.0;
  const text = renderFrame(base, 148, 43).toPlainString();

  // 1) 정직한 빈 상태 안내 문구가 렌더된다
  assert.ok(
    text.includes('현재 실행 중인 하위 워커가 없습니다'),
    '빈 상태 메시지 렌더'
  );

  // 2) 가짜 자리표 카드(explore/coder/verifier, search/grep/audit)가 없다
  for (const fake of ['explore', 'coder', 'verifier', 'search', 'grep', 'audit']) {
    assert.ok(!text.includes(fake), `자리표 카드 "${fake}" 미노출`);
  }

  // 3) 단일 수직 스템 — 3방향 팬아웃 갈래(레일 접합 문자)·초과 배지가 없다
  assert.ok(!/[┬┴┼]/.test(text), '3분기 팬아웃 스템 부재(단일 세로 와이어)');
  assert.ok(!text.includes('+2개 더'), '빈 상태에서 초과 배지 오탐 없음');

  // 4) 침착 대기 불변식 — 전부 idle이면 simTime이 달라도 프레임 100% 동일
  const f1 = renderFrame({ ...base, simTime: 1.0 }, 148, 43).toPlainString();
  const f2 = renderFrame({ ...base, simTime: 2.7 }, 148, 43).toPlainString();
  const f3 = renderFrame({ ...base, simTime: 13.4 }, 148, 43).toPlainString();
  assert.equal(f1, f2, 'simTime 1.0 vs 2.7 — 프레임 동일');
  assert.equal(f1, f3, 'simTime 1.0 vs 13.4 — 프레임 동일');

  // 5) 데모/명시 트랜스크립트 모드(liveWorkers === undefined)는 기존 3슬롯 cards 유지
  const demo = createInitialState('demo');
  const demoText = renderFrame(demo, 148, 43).toPlainString();
  assert.ok(demoText.includes('search'), '데모 모드 기존 cards 폴백 유지');
  assert.ok(!demoText.includes('현재 실행 중인 하위 워커가 없습니다'), '데모에는 빈 상태 미적용');
});

test('watch 모드 effort 진실성 — 미확인 effort는 숨기고 명시 지정 시에만 표시한다', () => {
  const watch = createInitialState('watch');
  assert.equal(watch.effortKnown, false);
  const watchText = renderFrame(watch, 148, 43).toPlainString();
  assert.ok(!watchText.includes('effort '), 'watch 기본 모드에서 허위 effort 게이지 미노출');

  // 사용자가 --effort medium 명시 또는 이벤트 수신 시에는 표시
  watch.effort = 'medium';
  watch.effortKnown = true;
  const explicitText = renderFrame(watch, 148, 43).toPlainString();
  assert.ok(explicitText.includes('effort ▮▮▯▯ medium'), '명시 effort는 정확히 표시');

  // demo 모드는 자체 시뮬레이션 effort를 표시
  const demo = createInitialState('demo');
  assert.equal(demo.effortKnown, true);
  const demoText = renderFrame(demo, 148, 43).toPlainString();
  assert.ok(demoText.includes('effort ▮▮▮▯ high'), 'demo 모드 effort 표시 유지');
});

test('foreground.argv 우선 — 초기 셸 런치의 스테일 --model을 현재 포그라운드 세션에 덮지 않는다', () => {
  const inferred = inferLiveWorkerSlot({
    address: 't165',
    agent: 'antigravity',
    state: 'live',
    status: 'working',
    cwd: '/tmp/my-repo',
    argv: [
      '/bin/zsh',
      '-lic',
      '"$@"; exec "$0" -li',
      '/bin/zsh',
      'agy',
      '--model',
      'gemini-4-neon-high',
      '--dangerously-skip-permissions',
    ],
    foregroundArgv: ['agy', '--dangerously-skip-permissions', '--conversation=4bc9e1bd'],
  });
  assert.equal(inferred?.shortModel, 'agy');
  assert.equal(inferred?.modelName, 'agy');
  const merged = mergeLiveRosterLabels(makeBaseLabels(), null, [
    normalizeTopLevelWorker(inferred!, {
      address: 't165',
      agent: 'antigravity',
      state: 'live',
      status: 'working',
    }),
  ]);
  assert.equal(merged.labels.lead, 'agy');
  assert.equal(merged.leadModelFlag, 'live session: agy');

  // 라이브 터미널 하단 상태줄에서 실측 model·effort 추출 (agy / pi)
  const agyWithFooter = inferLiveWorkerSlot(
    {
      address: 't165',
      agent: 'antigravity',
      state: 'live',
      status: 'working',
      cwd: '/tmp/my-repo',
      argv: ['/bin/zsh', '-lic', 'agy --model gemini-4-neon-high'],
      foregroundArgv: ['agy', '--dangerously-skip-permissions', '--conversation=4bc9e1bd'],
    },
    '● Edited 2 files\nesc to cancel                    auto · Gemini 4 Neon · medium\n'
  );
  assert.equal(agyWithFooter?.cli, 'agy');
  assert.equal(agyWithFooter?.model, 'Gemini 4 Neon');
  assert.equal(agyWithFooter?.effort, 'medium');
  assert.equal(agyWithFooter?.telemetryLine, 'agy · Gemini 4 Neon · medium');
  assert.equal(agyWithFooter?.activity, '● Edited 2 files');

  const piWithFooter = inferLiveWorkerSlot(
    {
      address: 't1r',
      agent: 'pi',
      state: 'live',
      status: 'done',
      cwd: '/tmp/my-repo',
      argv: ['/bin/zsh', '-l'],
      foregroundArgv: ['pi', ''],
    },
    '작업 완료\n↑675k ↓68k  (custom-provider) vendor/model-pro • max\nctx 15%\n'
  );
  assert.equal(piWithFooter?.cli, 'pi');
  assert.equal(piWithFooter?.model, 'vendor/model-pro');
  assert.equal(piWithFooter?.effort, 'max');
  assert.equal(piWithFooter?.telemetryLine, 'pi · glm-5.3 · max');
  assert.equal(piWithFooter?.activity, '작업 완료');
});

test('dg wrap 백그라운드 워커 — hc 터미널이 아니어도 상위 세션 소속으로 Workers에 잡힌다', async () => {
  const ps = [
    '  500     1 /bin/zsh -l',
    '  600   500 agy --dangerously-skip-permissions --conversation=abc',
    '  700   600 node /x/src/decision/dg.ts wrap --route file_select --tool-class file_edit --fork fk_1 --project /w/.worktrees/pi-cli-manager --stall-ms 1 --require-stdout',
    '  701   700 /home/u/.local/bin/devin -p --permission-mode dangerous -- 작업 내용 공백 포함',
    '  702   701 /home/u/.local/bin/devin acp --process-model=in-process',
    '  800   500 node /x/other.js',
  ].join('\n');
  const procs = findWrapProcesses(parsePsRows(ps));
  assert.equal(procs.length, 1);
  assert.equal(procs[0]?.cli, 'devin');
  assert.equal(procs[0]?.project, 'pi-cli-manager');
  assert.equal(procs[0]?.route, 'file_select');
  assert.ok(procs[0]?.ancestors.includes(600));

  const calls: string[][] = [];
  const syncerWorkers: LiveWorkerInfo[] = [];
  const syncer = createLiveRosterSyncer({
    repoDir: REPO_ROOT,
    onUpdate: (m) => {
      syncerWorkers.splice(0, syncerWorkers.length, ...m.workers);
    },
    intervalMs: 3_600_000,
    psRunner: async () => ps,
    execRunner: async (_file, args) => {
      calls.push([...args]);
      if (args[0] === 'ls') {
        return JSON.stringify({
          terminals: [
            { address: 't155', agent: 'antigravity', state: 'live', status: 'working', cwd: '/tmp/sample-ops' },
            { address: 't1x', agent: 'antigravity', state: 'live', status: 'idle', cwd: '/tmp/other-repo' },
          ],
        });
      }
      if (args[0] === 'get') {
        const pid = args[1] === 't155' ? 600 : 999;
        return JSON.stringify({ address: args[1], agent: 'antigravity', state: 'live', pid: 1, foreground: { pid, argv: ['agy'] } });
      }
      return '';
    },
  });
  try {
    await waitFor(() => syncerWorkers.some((w) => w.address === 'pid:700'));
    const wrapped = syncerWorkers.find((w) => w.address === 'pid:700');
    assert.ok(wrapped, 'wrap 워커 카드 생성');
    assert.equal(wrapped?.slot, 'coder');
    assert.equal(wrapped?.name, 'pi-cli-manager');
    assert.equal(wrapped?.repoTag, 'sample-ops');
    assert.equal(wrapped?.cli, 'devin');
    assert.equal(wrapped?.status, 'working');
  } finally {
    syncer.stop();
  }
});

test('dg wrap 고아 워커 — nohup 등으로 소유 세션 체인이 끊겨도 미소속 카드로 Workers에 잡힌다', async () => {
  const ps = [
    '  500     1 /bin/zsh -l',
    '67954     1 /x/target/release/dg wrap --route delegate_swarm --tool-class coder --label card-escalate-gate --stall-ms 900000 -- devin -p 작업',
    '68001 67954 devin --respect-workspace-trust false -p 작업',
  ].join('\n');
  const procs = findWrapProcesses(parsePsRows(ps));
  assert.equal(procs.length, 1);
  assert.equal(procs[0]?.label, 'card-escalate-gate');
  assert.equal(procs[0]?.projectPath, null);
  assert.ok(!procs[0]?.ancestors.includes(500), '고아 wrap은 소유 세션 후보(500)와 연결 없음');

  const syncerWorkers: LiveWorkerInfo[] = [];
  const syncer = createLiveRosterSyncer({
    repoDir: REPO_ROOT,
    onUpdate: (m) => {
      syncerWorkers.splice(0, syncerWorkers.length, ...m.workers);
    },
    intervalMs: 3_600_000,
    psRunner: async () => ps,
    execRunner: async (_file, args) => {
      if (args[0] === 'ls') {
        return JSON.stringify({
          terminals: [
            { address: 't155', agent: 'zsh', state: 'live', status: 'working', cwd: '/tmp/sample-ops' },
          ],
        });
      }
      if (args[0] === 'get') {
        return JSON.stringify({ address: args[1], agent: 'zsh', state: 'live', pid: 900, foreground: { pid: 500, argv: ['zsh'] } });
      }
      return '';
    },
  });
  try {
    await waitFor(() => syncerWorkers.some((w) => w.address === 'pid:67954'));
    const orphan = syncerWorkers.find((w) => w.address === 'pid:67954');
    assert.ok(orphan, '고아 wrap 워커 카드 생성');
    assert.equal(orphan?.slot, 'coder');
    assert.equal(orphan?.name, 'card-escalate-gate');
    assert.equal(orphan?.repoTag, '미소속');
    assert.equal(orphan?.cwd, null);
    assert.equal(orphan?.status, 'working');
    assert.ok(orphan?.activity.includes('소유 세션 없음'));
  } finally {
    syncer.stop();
  }

  // --project가 있으면 레포 스코프 필터를 그대로 적용(범위 밖 고아는 숨김), 없으면 미소속으로 표시
  const scopedPs = [
    '  500     1 /bin/zsh -l',
    '70000     1 dg wrap --project /tmp/scope-b -- devin -p 작업',
    '70001 70000 devin -p 작업',
    '71000     1 dg wrap --label no-project-orphan -- devin -p 작업',
    '71001 71000 devin -p 작업',
  ].join('\n');
  const scopedWorkers: LiveWorkerInfo[] = [];
  const scoped = createLiveRosterSyncer({
    repoDir: REPO_ROOT,
    repoFilterDir: '/tmp/scope-a',
    onUpdate: (m) => {
      scopedWorkers.splice(0, scopedWorkers.length, ...m.workers);
    },
    intervalMs: 3_600_000,
    psRunner: async () => scopedPs,
    execRunner: async (_file, args) => {
      if (args[0] === 'ls') return JSON.stringify({ terminals: [] });
      return '';
    },
  });
  try {
    await waitFor(() => scopedWorkers.some((w) => w.address === 'pid:71000'));
    assert.ok(!scopedWorkers.some((w) => w.address === 'pid:70000'), '스코프 밖 --project 고아는 미표시');
    assert.equal(scopedWorkers.find((w) => w.address === 'pid:71000')?.repoTag, '미소속');
  } finally {
    scoped.stop();
  }
});

test('watch 역할 카드 하단 — Lead/Verifier/Advisor/Workers 모두 실측 cli · model · effort 표시', () => {
  const st = createInitialState('watch');
  st.phase = '대기 중';
  st.leadTelemetry = 'agy · Gemini 4 Argon · medium';
  st.verifierTelemetry = 'pi · glm-5.3 · max';
  st.advisorTelemetry = 'pi · kimi-k3.1-pro · high';
  st.liveWorkers = [
    { name: 'pi-cli-manager', model: 'devin · auto · high', progress: 0, description: 'dg wrap', status: 'running' },
  ];
  const text = renderFrame(st, 148, 43).toPlainString();
  for (const line of [
    'agy · Gemini 4 Argon · medium',
    'pi · glm-5.3 · max',
    'pi · kimi-k3.1-pro · high',
    'devin · auto · high',
  ]) {
    assert.ok(text.includes(line), `하단 텔레메트리 노출: ${line}`);
  }
  // 실측 없으면 각 역할 하단은 '대기 중' — roster 모델명 미노출
  const idle = createInitialState('watch');
  const idleText = renderFrame(idle, 148, 43).toPlainString();
  assert.ok(!idleText.includes('pi:glm-5.3') && !idleText.includes('pi:gpt-6.2-sol'));
});

test('내장 서브에이전트 경고 배지 — invoke_subagent 실행 중 감지 및 완료 후 해제 + Lead 카드 표시', () => {
  const runningTail = [
    '{"step_index":10,"type":"PLANNER_RESPONSE","tool_calls":[{"name":"invoke_subagent","args":{"Role":"Reviewer"}}]}',
    '{"step_index":11,"type":"GENERIC","content":"Created the following subagent:\\n{\\n  \\"conversationId\\": \\"657931dc-d5b0-4118-8d76-dc2089606369\\"\\n}"}',
  ].join('\n');
  const warn = detectSubagentWarningFromTranscript(runningTail);
  assert.equal(warn, '⚠ 내장 서브에이전트 실행 중 (1개 · 관측 불가)');

  // 완료(sender=<id> 수신) 시 경고 해제
  const doneTail =
    runningTail +
    '\n{"step_index":15,"type":"SYSTEM_MESSAGE","content":"[Message] sender=657931dc-d5b0-4118-8d76-dc2089606369 content=done"}';
  assert.equal(detectSubagentWarningFromTranscript(doneTail), null);

  // TUI Lead 카드에 경고 배지 렌더링 검증
  const st = createInitialState('watch');
  st.subagentWarning = warn;
  const rendered = renderFrame(st, 148, 43).toPlainString();
  assert.ok(rendered.includes('⚠ 서브에이전트'), 'Lead 박스 우측 경고 라벨');
  assert.ok(rendered.includes('⚠ 내장 서브에이전트 실행 중'), 'Lead 카드 본문 경고 배지');
});

test('dg wrap -- 뒤 --model/--thinking 및 --label 추출 (자식 프로세스가 bare pi여도 유지)', () => {
  const ps = [
    '57156 77038 /x/target/release/dg wrap --route delegate_swarm --tool-class explore --label engine-rust-phase1-explore --stall-ms 240000 -- pi -p --mode json --model vendor/model-flash --thinking medium -- Analyze',
    '57182 57156 pi',
  ].join('\n');
  const procs = findWrapProcesses(parsePsRows(ps));
  assert.equal(procs.length, 1);
  assert.equal(procs[0]?.cli, 'pi');
  assert.equal(procs[0]?.model, 'vendor/model-flash');
  assert.equal(procs[0]?.effort, 'medium');
  assert.equal(procs[0]?.project, 'engine-rust-phase1-explore');
});

test('리드 transcript 최근 입출력 추출 — USER_INPUT / PLANNER_RESPONSE 파싱 및 리덕션', () => {
  const tail = [
    '{"type":"USER_INPUT","created_at":"2026-11-20T09:00:00Z","content":"<USER_REQUEST>상태 확인해줘 sk-secret1234567890abcd</USER_REQUEST>"}',
    '{"type":"GENERIC","created_at":"2026-11-20T09:00:01Z","content":"tool stdout"}',
    '{"type":"PLANNER_RESPONSE","created_at":"2026-11-20T09:00:05Z","content":"정상 동작 확인했습니다."}',
  ].join('\n');
  const io = extractRecentIoFromTranscript(tail, 10);
  assert.equal(io.length, 2);
  assert.equal(io[0]?.role, 'user');
  assert.ok(io[0]?.text.includes('상태 확인해줘'));
  assert.ok(!io[0]?.text.includes('sk-secret1234567890abcd'), '시크릿 리덕션');
  assert.equal(io[1]?.role, 'assistant');
  assert.equal(io[1]?.text, '정상 동작 확인했습니다.');

  // Claude Code / Codex / Gemini CLI 포맷 + opencode·hermes CLI 인식
  const claudeTail = [
    '{"type":"user","timestamp":"2026-11-20T09:00:00Z","message":{"content":"클로드 질문"}}',
    '{"type":"assistant","timestamp":"2026-11-20T09:00:02Z","message":{"content":[{"type":"text","text":"클로드 답변"}]}}',
  ].join('\n');
  assert.deepEqual(
    extractRecentIoFromTranscript(claudeTail, 10).map((e) => [e.role, e.text]),
    [
      ['user', '클로드 질문'],
      ['assistant', '클로드 답변'],
    ]
  );
  const codexTail = [
    '{"type":"event_msg","timestamp":"2026-11-20T09:00:00Z","payload":{"type":"user_message","message":"코덱스 요청"}}',
    '{"type":"event_msg","timestamp":"2026-11-20T09:00:03Z","payload":{"type":"agent_message","message":"코덱스 응답"}}',
  ].join('\n');
  assert.deepEqual(
    extractRecentIoFromTranscript(codexTail, 10).map((e) => [e.role, e.text]),
    [
      ['user', '코덱스 요청'],
      ['assistant', '코덱스 응답'],
    ]
  );
  const geminiJson = JSON.stringify({
    messages: [
      { type: 'user', content: '제미나이 질문' },
      { type: 'gemini', content: '제미나이 답변' },
    ],
  });
  assert.deepEqual(
    extractRecentIoFromTranscript(geminiJson, 10).map((e) => [e.role, e.text]),
    [
      ['user', '제미나이 질문'],
      ['assistant', '제미나이 답변'],
    ]
  );
  assert.equal(isActiveTopLevelSession({ address: 'tO', agent: 'opencode', state: 'live', status: 'working' }), true);
  assert.equal(isActiveTopLevelSession({ address: 'tH', agent: 'hermes', state: 'live', status: 'working' }), true);
});

// ---------- 이중 카드 방지(dg wrap 호스팅 터미널) + env 접두어 파싱 ----------

test('hc 터미널 이중 카드 방지 — 포그라운드가 dg wrap이면 hc 카드 미생성, 일반 bash는 유지', async () => {
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-wrapskip-')));
  const env = isolateRosterEnv(tmp);
  process.env.HERDR_ROSTER_PATH = path.join(tmp, 'roster.json');
  writeTempRoster(path.join(tmp, 'roster.json'), 't-wrap-prof', 'claude', 'claude-sonnet-4-6');
  const repoDir = path.join(tmp, 'my-repo');
  fs.mkdirSync(repoDir, { recursive: true });

  const lsJson = JSON.stringify({
    terminals: [
      // ① 직접 실행 — foreground가 `dg wrap`(dg/dg.ts 토큰 뒤 'wrap')
      { address: 'tDg', agent: 'dg', name: 'coder-direct', parent: 't0', state: 'live', status: 'working', cwd: repoDir },
      // ② env + bash -lc 단일 문자열 안 `…; dg wrap …` (실측 t1md 형태)
      { address: 'tEnv', agent: 'env', name: 'coder-envwrap', parent: 't0', state: 'live', status: 'working', cwd: repoDir },
      // ③ 일반 bash 실행 터미널 — 카드 유지 대상(워커 터미널의 fg가 일반 bash 스텝)
      { address: 'tSh', agent: 'pi', name: 'coder-shelljob', parent: 't0', state: 'live', status: 'working', cwd: repoDir },
    ],
  });
  const getJson = (addr: string): string => {
    if (addr === 'tDg') {
      return JSON.stringify({
        address: 'tDg',
        agent: 'dg',
        name: 'coder-direct',
        state: 'live',
        cwd: repoDir,
        status: 'working',
        argv: ['dg', 'wrap', '--label', 'direct', '--', 'pi', '--model', 'm-dg'],
        foreground: { pid: 900, argv: ['/x/target/release/dg', 'wrap', '--label', 'direct', '--', 'pi', '--model', 'm-dg'] },
      });
    }
    if (addr === 'tEnv') {
      return JSON.stringify({
        address: 'tEnv',
        agent: 'env',
        name: 'coder-envwrap',
        state: 'live',
        cwd: repoDir,
        status: 'working',
        argv: [
          'env',
          'HERDR_MERGE_GATE=1',
          'bash',
          '-lc',
          'cd /w/repo; dg wrap --label envwrap -- devin -p 작업',
        ],
        foreground: { pid: 901, argv: ['bash', '-lc', 'cd /w/repo; dg wrap --label envwrap -- devin -p 작업'] },
      });
    }
    return JSON.stringify({
      address: 'tSh',
      agent: 'pi',
      name: 'coder-shelljob',
      state: 'live',
      cwd: repoDir,
      status: 'working',
      argv: ['/b/pi', '--model', 'm-sh'],
      foreground: { pid: 902, argv: ['/bin/bash', 'build.sh'] },
    });
  };

  const updates: MergedLiveRoster[] = [];
  const syncer = createLiveRosterSyncer({
    repoDir: tmp,
    repoFilterDir: tmp,
    getWatchedLead: () => null,
    onUpdate: (m) => updates.push(m),
    intervalMs: 25,
    execRunner: async (_file, args) => {
      if (args[0] === 'ls') return lsJson;
      if (args[0] === 'get') return getJson(args[1]!);
      return '';
    },
  });
  try {
    await waitFor(() => updates.some((m) => m.workers.length >= 1));
    const merged = updates.find((m) => m.workers.length >= 1)!;
    const addrs = merged.workers.map((w) => w.address).sort();
    // ①② dg wrap 호스팅 터미널 카드 소멸(§3.5 ps wrap 카드가 같은 워커를 대신 표시),
    // ③ 일반 bash 실행 카드는 유지
    assert.deepEqual(addrs, ['tSh']);
    assert.equal(merged.workers[0]?.name, 'coder-shelljob');
  } finally {
    syncer.stop();
    env.restore();
    fs.rmSync(tmp, { recursive: true, force: true });
  }
});

test('findWrapProcesses env 접두어 — 런처/dash 토큰/BFS 자식 모두 env를 건너뛰고 실제 CLI를 본다', () => {
  // (1) 런처 env — `env VAR=1 dg wrap …` 라인 감지 자체가 env 때문에 놓치던 경우
  const ps1 = [
    '  500     1 /bin/zsh -l',
    '  900   500 env DGATE_PROBE=1 dg wrap --label env-launch -- pi --model probe-m',
    '  901   900 pi --model probe-m',
  ].join('\n');
  const procs1 = findWrapProcesses(parsePsRows(ps1));
  assert.equal(procs1.length, 1, 'env 접두 dg wrap 라인 감지');
  assert.equal(procs1[0]?.cli, 'pi');
  assert.equal(procs1[0]?.model, 'probe-m');
  assert.equal(procs1[0]?.label, 'env-launch');

  // (2) dash 토큰 env — `-- env VAR=1 pi …` → env 무시 후 pi·--model 파싱
  const ps2 = [
    '  500     1 /bin/zsh -l',
    '  910   500 node /x/src/decision/dg.ts wrap --label env-dash -- env PI_API=secret pi --model glm-5.3',
  ].join('\n');
  const procs2 = findWrapProcesses(parsePsRows(ps2));
  assert.equal(procs2.length, 1);
  assert.equal(procs2[0]?.cli, 'pi');
  assert.equal(procs2[0]?.model, 'glm-5.3');

  // (3) BFS 자식 env — 자식 프로세스가 `env VAR=1 pi …`여도 헤드 매칭·파싱
  const ps3 = [
    '  500     1 /bin/zsh -l',
    '  920   500 dg wrap --label env-child',
    '  921   920 env PI_TOOL=1 pi --model child-m',
  ].join('\n');
  const procs3 = findWrapProcesses(parsePsRows(ps3));
  assert.equal(procs3.length, 1);
assert.equal(procs3[0]?.cli, 'pi');
  assert.equal(procs3[0]?.model, 'child-m');
});

// ─── 역할 분류 — verifier가 Workers 카드(coder)로 새는 회귀 방지 ───────────────────
// 배경: wrap 슬롯을 라벨 부분문자열(`verify`)로 추론했기 때문에 정식 역할명 `verifier`·agy 세션명
// `neon`은 coder로 떨어져 Workers 카드에 뜨고, 반대로 주제에 역할어가 든 coder 라벨은
// verifier 패널로 빨려 들어갔다. 이제 ① `--role`/`HERDR_ROLE` 명시 ② 접두 테이블 ③ coder 폴백.

const wrapPs = (extra: string): string =>
  [
    '  500     1 /bin/zsh -l',
    `  700   500 node /x/src/decision/dg.ts wrap --route file_select --tool-class file_edit ${extra} -- /bin/echo hi`,
  ].join('\n');

const wrapSlotOf = (extra: string): string => {
  const proc = findWrapProcesses(parsePsRows(wrapPs(extra)))[0];
  assert.ok(proc, `wrap 프로세스가 잡혀야 함: ${extra}`);
  const tmp = fs.realpathSync(fs.mkdtempSync(path.join(os.tmpdir(), 'lws-slot-')));
  return wrapProcToWorker(proc, { address: 't500', state: 'live' }, tmp).slot;
};

test('inferLiveWorkerSlotFromName — 접두로만 판정(부분문자열 금지), 한글은 구분자 없이도 인정', () => {
  assert.equal(inferLiveWorkerSlotFromName('verifier-pr894'), 'verifier');
  assert.equal(inferLiveWorkerSlotFromName('verify-stage1'), 'verifier');
  assert.equal(inferLiveWorkerSlotFromName('neon-r1'), 'verifier');
  assert.equal(inferLiveWorkerSlotFromName('검증-g1'), 'verifier');
  assert.equal(inferLiveWorkerSlotFromName('검증g1'), 'verifier');
  assert.equal(inferLiveWorkerSlotFromName('w-verify-x'), 'verifier');
  assert.equal(inferLiveWorkerSlotFromName('research-hcdesign'), 'explore');
  assert.equal(inferLiveWorkerSlotFromName('exp-3'), 'explore');
  assert.equal(inferLiveWorkerSlotFromName('advisor-g3'), 'advisor');
  assert.equal(inferLiveWorkerSlotFromName('carbon-gate1-r1'), 'advisor');
  assert.equal(inferLiveWorkerSlotFromName('lead-pi-dispatch'), 'lead');
  assert.equal(inferLiveWorkerSlotFromName('argon-r1'), 'lead');
  // 주제에 역할어가 들어간 라벨 — 접두가 아니면 coder(null)
  assert.equal(inferLiveWorkerSlotFromName('fix-rust-verifier-observations'), null);
  assert.equal(inferLiveWorkerSlotFromName('pr-검증-수정'), null);
  assert.equal(inferLiveWorkerSlotFromName('expand-feature'), null);
  assert.equal(inferLiveWorkerSlotFromName('coder1-abc123'), null);
  assert.equal(inferLiveWorkerSlotFromName(''), null);
  assert.equal(inferLiveWorkerSlotFromName(null), null);
});

test('parseLiveWorkerSlot — 5종 + carbon 별칭, 대소문자 무시, 무효값은 null', () => {
  assert.equal(parseLiveWorkerSlot('verifier'), 'verifier');
  assert.equal(parseLiveWorkerSlot(' Carbon '), 'advisor');
  assert.equal(parseLiveWorkerSlot('LEAD'), 'lead');
  assert.equal(parseLiveWorkerSlot('verifer'), null); // 오타
  assert.equal(parseLiveWorkerSlot('verify'), null); // 라벨 접두어이지 슬롯값이 아니다
  assert.equal(parseLiveWorkerSlot(undefined), null);
});

test('wrap 슬롯 — `--role` 최우선, 라벨은 접두로만, 어긋나면 coder', () => {
  assert.equal(wrapSlotOf('--label verifier-pr894'), 'verifier'); // 과거 버그: verify≠verifier 로 coder였음
  assert.equal(wrapSlotOf('--label verify-stage1'), 'verifier');
  assert.equal(wrapSlotOf('--label neon-x'), 'verifier');
  assert.equal(wrapSlotOf('--label 검증-g1'), 'verifier');
  assert.equal(wrapSlotOf('--label fix-rust-verifier-observations'), 'coder'); // 과거 버그: verifier 패널으로 빨려 들어감
  assert.equal(wrapSlotOf('--label research-hcdesign'), 'explore');
  assert.equal(wrapSlotOf('--label advisor-g3'), 'advisor');
  assert.equal(wrapSlotOf('--label lead-x'), 'coder'); // 라벨만으로 wrap 워커가 리드가 되지는 않는다
  assert.equal(wrapSlotOf('--label coder-s3b-claude-devin'), 'coder');
  assert.equal(wrapSlotOf('--label whatever'), 'coder');
  // 명시 --role이 라벨보다 우선, 무효값은 라벨 접두로 폴백
  assert.equal(wrapSlotOf('--role explore --label verifier-x'), 'explore');
  assert.equal(wrapSlotOf('--role carbon --label z'), 'advisor');
  assert.equal(wrapSlotOf('--role lead --label z'), 'lead'); // 명시면 인정
  assert.equal(wrapSlotOf('--role bogus --label verify-x'), 'verifier');
  assert.equal(wrapSlotOf('--role bogus --label whatever'), 'coder');
});

test('inferLiveWorkerSlot — agy 세션명 neon/argon을 HERDR_ROLE 없이 verifier/lead로, 하위 lead는 coder', () => {
  const base: HcTerminalDetail = { address: 't1', agent: 'agy', state: 'live', status: 'working' };
  assert.equal(inferLiveWorkerSlot({ ...base, name: 'neon-r1' })?.slot, 'verifier');
  assert.equal(inferLiveWorkerSlot({ ...base, name: 'verify-r1' })?.slot, 'verifier');
  assert.equal(inferLiveWorkerSlot({ ...base, name: 'argon-r1' })?.slot, 'lead');
  assert.equal(inferLiveWorkerSlot({ ...base, name: 'argon-r1', parent: 't0' })?.slot, 'coder');
  assert.equal(inferLiveWorkerSlot({ ...base, name: 'carbon-gate1-r1' })?.slot, 'advisor');
  assert.equal(inferLiveWorkerSlot({ ...base, name: 'fix-rust-verifier-observations' })?.slot, 'coder');
  // HERDR_ROLE 우선순위 유지(이름보다 앞선다)
  assert.equal(
    inferLiveWorkerSlot({ ...base, name: 'lead-x', argv: ['env', 'HERDR_ROLE=verifier', 'pi'] })?.slot,
    'verifier'
  );
});

test('`dg wrap --role` — 무효값은 UsageError(exit 2)로 즉시 실패, 유효값은 그대로 실행하며 fork 메타에 cli·model·role 기록', async () => {
  const dgPath = path.join(REPO_ROOT, 'src', 'decision', 'dg.ts');
  const env = {
    ...process.env,
    DGATE_DB_PATH: path.join(os.tmpdir(), `lws-slot-unused-${process.pid}.db`),
    DECISION_ORCHESTRATOR_DB_PATH: undefined,
    GEMINI_TRICK_DB_PATH: undefined,
  };
  const bad = spawnSync(
    process.execPath,
    [dgPath, 'wrap', '--route', 'file_select', '--tool-class', 'file_edit', '--role', 'verifer', '--', '/bin/echo', 'hi'],
    { env, encoding: 'utf8', timeout: 30_000 }
  );
  assert.notEqual(bad.status, 0, '오타 --role은 실패해야 함');
  assert.match(bad.stderr, /invalid --role "verifer"/);

  const ok = spawnSync(
    process.execPath,
    [dgPath, 'wrap', '--route', 'file_select', '--tool-class', 'file_edit', '--role', 'verifier', '--label', 'verifier-t1', '--json', '--', '/bin/echo', '--model', 'glm-zcode/glm-5.4', 'hi'],
    { env, encoding: 'utf8', timeout: 30_000 }
  );
  assert.equal(ok.status, 0, `유효 --role 실행 stderr=${ok.stderr}`);

  // fork 메타에 워커 귀속 정보(cli·model·role)가 남아야 모델별 성공률 집계가 가능하다.
  const { DatabaseSync: Sql } = await import('node:sqlite');
  const db = new Sql(env.DGATE_DB_PATH as string);
  try {
    const row = db
      .prepare(`SELECT metadata_json AS m FROM forks ORDER BY created_at_ms DESC LIMIT 1`)
      .get() as { m: string } | undefined;
    assert.ok(row, 'wrap이 fork를 발급해야 한다');
    const meta = JSON.parse(row!.m) as Record<string, unknown>;
    assert.equal(meta['role'], 'verifier', 'fork 메타에 역할 기록');
    assert.equal(meta['cli'], 'echo', 'fork 메타에 CLI 기록');
    assert.equal(meta['model'], 'glm-zcode/glm-5.4', 'fork 메타에 모델 기록');
  } finally {
    db.close();
  }
});
