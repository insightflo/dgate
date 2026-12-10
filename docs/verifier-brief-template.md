# Verifier Brief Template

> [Docs Hub](./README.md)

`dg dispatch --brief-file <path>`가 strict 모드에서 기계 검증하는 브리프 형식이다. 실제 브리프는 `.herdr/verify/<fork_id>-brief.md`에 작성하고, 판정 결과는 `.herdr/verify/<fork_id>-verdict.json`에 남긴다.

## Copy-pasteable minimal brief

```markdown
# Verifier Brief — fk_000000000000

## Standards

- 위반 없음. 또는 위반 근거를 `path/to/file.ts:123` 형식으로 작성한다.

## Spec

- `docs/example-requirement.md:12` — 원본 요구사항 인용과 실제 구현 대조 결과를 작성한다.

## Merge Danger

door: two-way
blast_radius: 변경이 틀렸을 때 깨질 수 있는 범위를 1~500자로 작성한다.
```

## Copy-pasteable full brief

```markdown
# Verifier Brief — fk_000000000000

- fork_id: fk_000000000000
- 원래 요구사항: 원본 task·요구 문서 또는 임무 파일 경로를 리드가 위임한 그대로 인용한다.
- diff 경로: `git diff <base>...HEAD` 또는 검증 대상 worktree 경로를 적는다.
- 검증 시점 HEAD: `git rev-parse HEAD`의 full SHA를 적는다.
- 테스트 명령과 결과: 실행한 명령과 pass/fail 결과를 그대로 적는다.

## Standards

문서화된 저장소 표준과 Fowler 냄새 베이스라인을 분리해 검토한다. 문서화된 표준이 베이스라인보다 우선한다.

- 위반 또는 판단 보조 항목 — 근거: `path/to/file.ts:123`
- 위반이 없으면 `위반 없음`이라고 명시한다.

## Spec

원본 요구사항 충실도를 (a) 누락/부분 구현, (b) 범위 초과, (c) 구현됐지만 잘못된 요구사항으로 나눠 검토한다. 각 항목에는 원본 요구사항 문장과 `file:line` anchor를 붙인다.

- `docs/example-requirement.md:12` — 요구사항 인용 → 실제 구현 대조 결과
- 충족 항목만 있으면 `충족`이라고 명시한다.

## Merge Danger

door: two-way
blast_radius: 변경이 틀렸을 때 깨질 수 있는 것 — 영향 반경 요약, 1~500자
```

`door:`는 `two-way`(되돌리기 저렴) 또는 `one-way`(되돌리기 어려움)만 사용한다. `blast_radius:`는 비워 두지 않는다.

## Strict validation contract

strict dispatch가 요구하는 최소 키는 다음과 같다.

- `## Standards` — 기술 표준 위반과 근거
- `## Spec` — 요구사항 누락·범위 초과·잘못된 구현과 `file:line` anchor
- `## Merge Danger` — 합류 위험
- `door:` — `one-way` 또는 `two-way`
- `blast_radius:` — 비어 있지 않은 영향 반경(500자 이하)

파일은 64KB 이하의 유효한 UTF-8이어야 한다. PASS 판정이라도 `.herdr/verify/<fork_id>-verdict.json`을 만들고 `dg backprop --fork <FORK_ID> --verdict-file .herdr/verify/<FORK_ID>-verdict.json --expected-head <SHA>`로 역귀속해야 검증이 닫힌다.
