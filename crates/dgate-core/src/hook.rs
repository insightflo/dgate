//! 네이티브 훅 가드·수집기 — `.agents/hooks/dg-hook.ts` (plan-r2.1 §6.2, B4, N-NEW-1
//! 교정판)의 Rust 포팅.
//!
//! 목적: `--guard`(PreToolUse)가 위임 채널(`HERDR_DELEGATE_MODE=hc`)·읽기전용
//! (`HERDR_READONLY=1`) 위반을 차단하고, `--collect`(PostToolUse)가 도구 결과를
//! SQLite WAL SSOT에 기록한다.
//!
//! 외부 연결:
//! - stdin: `{"toolCall":{"id","name","args"},"stepIdx","conversationId","cwd",
//!   "transcriptPath"[,"error"]}`.
//! - stdout: guard → `{"decision":"allow"|"deny","reason":...}` / collect → `{}`.
//! - collect은 Wave 1A `db`·`engine` 모듈의 `open_db_safe`·`record_tool_outcome`·
//!   `resolve_project_identity`·`classify_tool`·`is_self_invocation`과 `redact`의
//!   `redact_secrets`를 재사용한다(단일 구현 원칙).
//!
//! 주의:
//! - guard는 `HERDR_READONLY=1`일 때 **fail-closed**: stdin JSON 파싱 실패·`toolCall`
//!   누락·내부 예외 시 `{"decision":"deny","reason":"readonly guard: fail-closed"}`.
//! - readonly 가드(B1·N-b): 명령 문자열의 개행·CR·널바이트 다중명령, 허용 명령의
//!   쓰기·외부실행 플래그(`--output`·`--pre`·`--import` 등), 셸 실행 도구 별칭
//!   (`bash`·`shell`·`exec`·`powershell`)와 소문자 `write`·`edit`까지 전부 차단한다.
//! - collect은 **fail-open**: 어떤 파싱 실패·DB 오류·잠금(`busy_timeout=250ms`)이어도
//!   `{}` 반환 후 정상 종료 — 에이전트 도구 루프를 절대 정지시키지 않는다(§3.5).
//! - DB 기록은 `HERDR_DB_WRITE == "1"` AND `DECISION_READONLY != "1"`일 때만 수행.
//! - env 접근은 [`HookEnv`] 주입형으로 처리한다 — 테스트가 실제 프로세스 env를
//!   건드리지 않고 판정을 재현한다.

use std::collections::BTreeMap;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::verdict::resolve_git_head;

use crate::db::{open_db_safe, resolve_project_identity, OpenDbOptions};
use crate::engine::{classify_tool, is_self_invocation, record_tool_outcome, EventSource, RecordInput};
use crate::redact::redact_secrets;

const DELEGATE_DENY_REASON: &str = "Delegation must use hc CLI in herdr-quad mode";
const FAIL_CLOSED_REASON: &str = "readonly guard: fail-closed";
const DENY_MULTILINE_REASON: &str = "readonly guard: multiline/control char denied";
const DENY_NOT_WHITELISTED_REASON: &str = "readonly guard: command not whitelisted";

pub const EVIDENCE_COUNTER_SCHEMA_VERSION: u32 = 1;
pub const EVIDENCE_LOG_FILE_NAME: &str = "evidence-counters.jsonl";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceCounterOutcome {
    Matched,
    Blocked,
    Applied,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvidenceCounterRecord {
    pub schema_version: u32,
    pub ts_ms: i64,
    pub project_id: String,
    pub session_id: String,
    pub rule_id: String,
    pub outcome: EvidenceCounterOutcome,
}

pub fn resolve_evidence_log_path(env: &HookEnv) -> Option<PathBuf> {
    if let Some(custom) = env
        .get("DGATE_EVIDENCE_LOG")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        return Some(PathBuf::from(custom));
    }
    if let Some(xdg) = env
        .get("XDG_STATE_HOME")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
    {
        return Some(PathBuf::from(xdg).join("dgate").join(EVIDENCE_LOG_FILE_NAME));
    }
    env.get("HOME")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
        .map(|home| {
            PathBuf::from(home)
                .join(".local")
                .join("state")
                .join("dgate")
                .join(EVIDENCE_LOG_FILE_NAME)
        })
}

pub fn record_evidence_counter(env: &HookEnv, record: &EvidenceCounterRecord) -> bool {
    let Some(path) = resolve_evidence_log_path(env) else {
        return false;
    };
    if let Some(parent) = path.parent() {
        if std::fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let Ok(mut line) = serde_json::to_string(record) else {
        return false;
    };
    line.push('\n');
    let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) else {
        return false;
    };
    file.write_all(line.as_bytes()).is_ok()
}

/// hc 단일 위임 채널 강제 — `HERDR_DELEGATE_MODE=hc` 세션에서 무조건 deny
const DELEGATE_DENY_TOOLS: [&str; 3] = ["invoke_subagent", "manage_subagents", "swarm"];

/// `HERDR_READONLY=1` 무조건 deny — 실측 존재 도구 (§6.2/B4)
const READONLY_DENY_TOOLS: [&str; 6] = [
    "write_file",
    "edit_file",
    "manage_subagents",
    "schedule",
    "manage_task",
    "invoke_subagent",
];

/// 타 CLI 호환 별칭 (실측 미존재 — 주석 분리 후 동일 deny, §6.2 / N-b: 소문자 write·edit 포함)
const READONLY_DENY_TOOL_ALIASES: [&str; 5] = [
    "replace_file_content",
    "multi_replace_file_content",
    "swarm",
    "write",
    "edit",
];

/// 셸 실행 계열 도구명 — `run_command`와 동일한 읽기전용 명령 검증을 거친다 (N-b)
const SHELL_EXEC_TOOL_NAMES: [&str; 5] = ["run_command", "bash", "shell", "exec", "powershell"];

/// 리드 과다 직접 탐색 soft 경고 대상 도구명(비-`.herdr` 소스/로그 읽기·검색).
const LEAD_EXPLORE_TOOL_NAMES: [&str; 13] = [
    "read_file",
    "Read",
    "read",
    "grep_search",
    "Grep",
    "grep",
    "find_by_name",
    "Glob",
    "glob",
    "find",
    "list_dir",
    "LS",
    "ls",
];
const DEFAULT_LEAD_EXPLORE_WARN_THRESHOLD: u32 = 5;
const LEAD_EXPLORE_WINDOW_MS: i64 = 10 * 60 * 1000;

// ---------- 머지 게이트(자문 완료 관문 집행) ----------

/// advisor pass 유효 창 — pass 1건으로 이어지는 즉시 머지만 허용(30분).
pub const ADVISOR_PASS_TTL_MS: u64 = 30 * 60 * 1000;

/// 병합·발행 명령 패턴 — `gh pr merge` 전체 변형 + main/master 직접 push.
pub fn is_merge_publish_command(raw: &str) -> bool {
    if raw.contains("gh pr merge") {
        return true;
    }
    if raw.contains("git push") {
        const REF_HIT: [&str; 6] = [" main", ":main", "/main", " master", ":master", "/master"];
        return REF_HIT.iter().any(|p| raw.contains(p));
    }
    false
}

/// sublead 기본 머지 금지 명령 패턴(docs/sublead-design.md 항목 8) —
/// `gh pr merge`·main/master 직접 push 외에 `git merge`도 차단한다.
/// 피처 브랜치 푸시(`git push -u origin feat/...`)는 허용해 READY_PR 핸드오프를 유지한다.
pub fn is_sublead_merge_command(raw: &str) -> bool {
    is_merge_publish_command(raw) || raw.contains("git merge")
}

/// Merge Seal 스키마 버전 — v1(mtime만 검사)은 폐기, JSON 봉인 계약으로 교체(HARNESS-D1).
pub const MERGE_SEAL_SCHEMA_VERSION: u32 = 2;
/// Merge Seal 파일 종류 식별자 — 더미 `{}`·오류 JSON·마크다운과 구별한다.
pub const MERGE_SEAL_KIND: &str = "dgate-merge-seal";

/// sha256 hex — Merge Seal의 diff_fingerprint·verdict_sha256 계산 공용 헬퍼.
pub fn sha256_hex(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut h = Sha256::new();
    h.update(data);
    let out = h.finalize();
    let mut s = String::with_capacity(out.len() * 2);
    for b in out {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

/// advisor-g3 pass 발급 머지 봉인 — 발행 명령(`gh pr merge <num>`·main/master push)과
/// 1:1로 결속된다. `write_merge_seal`로만 발급되고 `verify_merge_seal_for_command`가
/// 스키마·TTL·PR번호·HEAD 결속을 명령 문맥에 맞게 검증한다(단순 mtime 신뢰 금지).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeSeal {
    pub schema_version: u32,
    pub kind: String,
    pub fork_id: String,
    pub repository_root: String,
    pub head_sha: String,
    pub diff_fingerprint: String,
    pub pr_number: Option<u64>,
    pub verdict_sha256: Option<String>,
    /// 반드시 `"pass"`여야 한다(그 외 판정은 봉인 자체가 무효).
    pub decision: String,
    pub issued_at_ms: u64,
    pub expires_at_ms: u64,
}

/// Merge Seal 발급 — fork_id를 파일명 안전 문자(`[A-Za-z0-9_-]`)로 정규화해
/// `<repo_dir>/.herdr/verify/advisor-pass-<fork_id>.json`에 원자적(tmp+rename)으로 쓴다.
pub fn write_merge_seal(repo_dir: &Path, seal: &MergeSeal) -> Result<PathBuf, String> {
    let safe_fork: String = seal
        .fork_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if safe_fork.is_empty() {
        return Err("merge seal: fork_id가 비어 파일명을 만들 수 없음".to_string());
    }
    let verify_dir = repo_dir.join(".herdr").join("verify");
    std::fs::create_dir_all(&verify_dir)
        .map_err(|e| format!("merge seal 디렉터리 생성 실패 {}: {e}", verify_dir.display()))?;
    let final_path = verify_dir.join(format!("advisor-pass-{safe_fork}.json"));
    let tmp = verify_dir.join(format!(".advisor-pass-{safe_fork}.json.tmp"));
    let body =
        serde_json::to_string(seal).map_err(|e| format!("merge seal 직렬화 실패: {e}"))?;
    std::fs::write(&tmp, &body)
        .map_err(|e| format!("merge seal 쓰기 실패 {}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &final_path)
        .map_err(|e| format!("merge seal 교체 실패 {}: {e}", final_path.display()))?;
    Ok(final_path)
}

/// Merge Seal 검색 디렉터리 후보 — cwd에서 위로 4단계 + `git rev-parse --git-common-dir`
/// 폴백(연결 worktree의 `.git` 파일은 메인 저장소를 가리키므로 worktree에서 병합할 때
/// 메인 저장소 봉인을 찾는다).
fn merge_seal_candidate_dirs(cwd: Option<&str>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let Some(cwd_s) = cwd.filter(|s| !s.trim().is_empty()) else {
        return out;
    };
    let mut dir = PathBuf::from(cwd_s);
    for _ in 0..4 {
        out.push(dir.join(".herdr").join("verify"));
        if !dir.pop() {
            break;
        }
    }
    let git_ok = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd_s)
        .args(["rev-parse", "--git-common-dir"])
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()
        .filter(|o| o.status.success());
    if let Some(o) = git_ok {
        let raw = String::from_utf8_lossy(&o.stdout).trim().to_string();
        if !raw.is_empty() {
            let common = PathBuf::from(&raw);
            let resolved = if common.is_absolute() {
                common
            } else {
                Path::new(cwd_s).join(common)
            };
            // 메인 `.git` 디렉터리의 상위가 저장소 루트다.
            if let Some(root) = resolved.parent() {
                let cand = root.join(".herdr").join("verify");
                if !out.contains(&cand) {
                    out.push(cand);
                }
            }
        }
    }
    out
}

/// 봉인 파일 1건 검증 — 스키마·종류·판정·head_sha hex·TTL 상·하한·파일 mtime 신선도.
fn parse_merge_seal(path: &Path, now: u64, mtime_ms: i64) -> Result<MergeSeal, String> {
    let raw =
        std::fs::read_to_string(path).map_err(|e| format!("봉인 읽기 실패: {e}"))?;
    let seal: MergeSeal = serde_json::from_str(&raw)
        .map_err(|e| format!("봉인 JSON 파싱 실패(더미·마크다운 불가): {e}"))?;
    if seal.schema_version != MERGE_SEAL_SCHEMA_VERSION {
        return Err(format!(
            "schema_version 불일치: {} (지원 {})",
            seal.schema_version, MERGE_SEAL_SCHEMA_VERSION
        ));
    }
    if seal.kind != MERGE_SEAL_KIND {
        return Err(format!("kind 불일치: {:?}", seal.kind));
    }
    if seal.decision != "pass" {
        return Err(format!("decision 불일치: {:?}", seal.decision));
    }
    let head_hex = seal.head_sha.len() >= 7
        && seal.head_sha.chars().all(|c| c.is_ascii_hexdigit());
    if !head_hex {
        return Err("head_sha가 7자 이상 hex가 아님".to_string());
    }
    if seal.expires_at_ms <= now {
        return Err("만료된 봉인(expired)".to_string());
    }
    if seal.expires_at_ms > seal.issued_at_ms.saturating_add(ADVISOR_PASS_TTL_MS) {
        return Err("TTL 상한 초과(위조 의심)".to_string());
    }
    if seal.issued_at_ms > now.saturating_add(60_000) {
        return Err("미래 시각 발급(시계 이상)".to_string());
    }
    if mtime_ms >= 0 && now.saturating_sub(mtime_ms as u64) > ADVISOR_PASS_TTL_MS {
        return Err("봉인 파일 mtime 만료".to_string());
    }
    Ok(seal)
}

/// `gh pr merge` 명령에서 PR 번호 추출 — 위치 인자(`gh pr merge 42 --squash`),
/// 플래그 뒤 위치 인자(`gh pr merge --squash 42`), URL(`…/pull/42`) 전부 지원.
fn extract_gh_pr_merge_number(raw: &str) -> Option<u64> {
    let pos = raw.find("gh pr merge")?;
    let tail = &raw[pos + "gh pr merge".len()..];
    for tok in tail.split_whitespace() {
        if let Some(p) = tok.find("/pull/") {
            let digits: String = tok[p + 6..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty() {
                if let Ok(n) = digits.parse() {
                    return Some(n);
                }
            }
            continue;
        }
        if tok.starts_with('-') {
            continue;
        }
        if let Ok(n) = tok.parse() {
            return Some(n);
        }
    }
    None
}

/// 명령 결속 검증 — `gh pr merge <num>`은 PR 번호(명령에 번호가 있으면) 결속,
/// 번호 없는 merge와 main/master push는 현재 HEAD 결속(HEAD 불일치 머지 차단).
fn seal_matches_command(
    cwd: Option<&str>,
    raw_cmd: &str,
    seal: &MergeSeal,
) -> Result<(), String> {
    if raw_cmd.contains("gh pr merge") {
        if let Some(pr) = extract_gh_pr_merge_number(raw_cmd) {
            if seal.pr_number != Some(pr) {
                return Err(format!(
                    "PR 번호 불일치: 봉인={} 명령={pr}",
                    seal.pr_number
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "없음".to_string())
                ));
            }
            return Ok(());
        }
        let head = resolve_git_head(Path::new(cwd.unwrap_or(".")));
        if head.as_deref() != Some(seal.head_sha.as_str()) {
            return Err("HEAD 불일치(봉인된 head_sha와 현재 HEAD가 다름)".to_string());
        }
        return Ok(());
    }
    if raw_cmd.contains("git push") {
        let head = resolve_git_head(Path::new(cwd.unwrap_or(".")));
        if head.as_deref() != Some(seal.head_sha.as_str()) {
            return Err("HEAD 불일치(봉인된 head_sha와 현재 HEAD가 다름)".to_string());
        }
        return Ok(());
    }
    Ok(())
}

/// 명령 인식 Merge Seal 검증 — `advisor-pass*`(단, `.used` 제외) 파일들을 엄격 파싱해
/// 유효·명령 결속 통과 시 봉인 경로를 반환한다. 더미 `{}`·오류 JSON·만료·TTL 초과·
/// PR번호/HEAD 불일치는 전부 `Err`(fail-closed)이다.
pub fn verify_merge_seal_for_command(
    cwd: Option<&str>,
    raw_cmd: &str,
    now_ms: u64,
) -> Result<PathBuf, String> {
    let dirs = merge_seal_candidate_dirs(cwd);
    let mut scanned = 0usize;
    let mut last_err = String::new();
    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in entries.flatten() {
            let fname = e.file_name().to_string_lossy().into_owned();
            if !fname.starts_with("advisor-pass") || fname.ends_with(".used") {
                continue;
            }
            scanned += 1;
            let path = e.path();
            let mtime_ms = e
                .metadata()
                .and_then(|md| md.modified())
                .ok()
                .and_then(|m| m.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_millis() as i64)
                .unwrap_or(-1);
            match parse_merge_seal(&path, now_ms, mtime_ms) {
                Ok(seal) => match seal_matches_command(cwd, raw_cmd, &seal) {
                    Ok(()) => return Ok(path),
                    Err(err) => last_err = err,
                },
                Err(err) => last_err = err,
            }
        }
    }
    Err(if scanned == 0 {
        "유효한 advisor-pass 봉인 후보가 없음".to_string()
    } else {
        last_err
    })
}

/// (하위 호환 공개 계약) 유효한 봉인 존재만 확인 — 명령 결속 검사는 생략.
/// guard 본체는 `verify_merge_seal_for_command(cwd, raw_cmd, now)`을 직접 쓴다.
pub fn has_fresh_advisor_pass(cwd: Option<&str>) -> bool {
    let now = now_ms().max(0) as u64;
    verify_merge_seal_for_command(cwd, "", now).is_ok()
}

#[cfg(test)]
mod merge_gate_tests {
    use super::*;

    fn gate_env() -> HookEnv {
        let mut e = HookEnv::isolated();
        e.set("HERDR_MERGE_GATE", "1");
        e
    }

    fn cmd_json_with_cwd(cmd: &str, cwd: &str) -> String {
        serde_json::json!({
            "toolCall": {"name": "run_command", "args": {"CommandLine": cmd}},
            "cwd": cwd
        })
        .to_string()
    }

    fn now_u64() -> u64 {
        super::now_ms().max(0) as u64
    }

    fn seal_now(now: u64, pr: Option<u64>, head: &str) -> MergeSeal {
        MergeSeal {
            schema_version: MERGE_SEAL_SCHEMA_VERSION,
            kind: MERGE_SEAL_KIND.to_string(),
            fork_id: "fk_test".to_string(),
            repository_root: "/repo".to_string(),
            head_sha: head.to_string(),
            diff_fingerprint: sha256_hex(b"diff"),
            pr_number: pr,
            verdict_sha256: Some(sha256_hex(b"verdict")),
            decision: "pass".to_string(),
            issued_at_ms: now,
            expires_at_ms: now + ADVISOR_PASS_TTL_MS,
        }
    }

    #[test]
    fn merge_gate_seal_negative_matrix() {
        let env = gate_env();
        let tmp = std::env::temp_dir().join(format!("dg-mg-neg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join(".herdr/verify")).unwrap();
        let cwd = tmp.to_str().unwrap().to_string();
        let now = now_u64();
        let head = "0123456789abcdef0123456789abcdef01234567";
        let blocked = |cmd: &str| {
            let out = run_hook_mode("--guard", &cmd_json_with_cwd(cmd, &cwd), &env);
            assert!(out.contains("advisor pass"), "차단 기대 cmd={cmd} out={out}");
        };

        // 더미 `{}`·마크다운 오류 파일 — 봉인이 아니다(기존 mtime-only 가드의 실제 사고 재현)
        std::fs::write(tmp.join(".herdr/verify/advisor-pass-dummy.json"), "{}").unwrap();
        std::fs::write(tmp.join(".herdr/verify/advisor-pass-error.md"), "# error\nnot json").unwrap();
        blocked("gh pr merge 1 --squash");
        std::fs::remove_file(tmp.join(".herdr/verify/advisor-pass-dummy.json")).unwrap();
        std::fs::remove_file(tmp.join(".herdr/verify/advisor-pass-error.md")).unwrap();

        let cases: Vec<(MergeSeal, &str)> = vec![
            // 만료(expired)
            (
                MergeSeal {
                    issued_at_ms: now.saturating_sub(120_000),
                    expires_at_ms: now.saturating_sub(30_000),
                    ..seal_now(now, Some(2), head)
                },
                "gh pr merge 2 --squash",
            ),
            // TTL 상한 초과(위조 — far-future expiry)
            (
                MergeSeal {
                    expires_at_ms: now + ADVISOR_PASS_TTL_MS + 60_000,
                    ..seal_now(now, Some(3), head)
                },
                "gh pr merge 3 --squash",
            ),
            // schema_version 불일치
            (MergeSeal { schema_version: 1, ..seal_now(now, Some(4), head) }, "gh pr merge 4 --squash"),
            // kind 불일치
            (MergeSeal { kind: "advisor-pass".to_string(), ..seal_now(now, Some(5), head) }, "gh pr merge 5 --squash"),
            // decision 불일치
            (MergeSeal { decision: "fail".to_string(), ..seal_now(now, Some(6), head) }, "gh pr merge 6 --squash"),
            // head_sha 비hex(7자 미만)
            (MergeSeal { head_sha: "zzzz".to_string(), ..seal_now(now, Some(7), head) }, "gh pr merge 7 --squash"),
            // PR 번호 불일치(봉인 41, 명령 42)
            (seal_now(now, Some(41), head), "gh pr merge 42 --squash"),
        ];
        for (seal, cmd) in cases {
            let path = write_merge_seal(&tmp, &seal).unwrap();
            blocked(cmd);
            std::fs::remove_file(&path).unwrap();
        }

        // HEAD 결속 불일치 — 비 git 디렉터리에서는 HEAD를 못 구하므로 push·bare merge 모두 차단
        let path = write_merge_seal(&tmp, &seal_now(now, None, head)).unwrap();
        blocked("git push origin main");
        blocked("gh pr merge --squash");
        std::fs::remove_file(&path).unwrap();
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn merge_seal_verifier_unit_matrix() {
        let tmp = std::env::temp_dir().join(format!("dg-mg-unit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(tmp.join(".herdr/verify")).unwrap();
        let cwd = tmp.to_str().unwrap();
        let now = now_u64();
        let head = "123456789abcdef0123456789abcdef01234567";

        // 발급 → 검증(경로 일치)
        let seal = seal_now(now, Some(42), head);
        let path = write_merge_seal(&tmp, &seal).unwrap();
        assert_eq!(
            verify_merge_seal_for_command(Some(cwd), "gh pr merge 42 --squash", now),
            Ok(path)
        );
        // URL·플래그 뒤 번호 형태도 동일 PR 결속
        assert!(verify_merge_seal_for_command(Some(cwd), "gh pr merge --squash 42", now).is_ok());
        assert!(
            verify_merge_seal_for_command(Some(cwd), "gh pr merge https://github.com/o/r/pull/42", now).is_ok()
        );
        assert_eq!(extract_gh_pr_merge_number("gh pr merge 837 --squash"), Some(837));
        assert_eq!(extract_gh_pr_merge_number("gh pr merge --squash 99"), Some(99));
        assert_eq!(extract_gh_pr_merge_number("gh pr merge --squash"), None);
        assert_eq!(extract_gh_pr_merge_number("git push origin main"), None);

        // 만료 시각 이후엔 거부·PR 불일치 거부
        assert!(verify_merge_seal_for_command(Some(cwd), "gh pr merge 42 --squash", now + ADVISOR_PASS_TTL_MS + 1).is_err());
        assert!(verify_merge_seal_for_command(Some(cwd), "gh pr merge 43 --squash", now).is_err());
        // 명령 결속 없는 경로(has_fresh_advisor_pass) — 봉인 존재만으로 통과
        assert!(has_fresh_advisor_pass(Some(cwd)));
        assert!(!has_fresh_advisor_pass(Some("/nonexistent-dg-mg-unit")));
        assert!(!has_fresh_advisor_pass(None));
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn merge_seal_head_binding_in_real_repo() {
        let env = gate_env();
        let tmp = std::env::temp_dir().join(format!("dg-mg-git-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let cwd_s = tmp.display().to_string();
        for args in [
            vec!["init", "-q"],
            vec!["config", "user.email", "t@t.t"],
            vec!["config", "user.name", "t"],
            vec!["commit", "--allow-empty", "-q", "-m", "init"],
        ] {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(&cwd_s)
                .args(&args)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {:?} 실패: {}", args, String::from_utf8_lossy(&out.stderr));
        }
        let head = resolve_git_head(&tmp).expect("HEAD 해석");
        let now = now_u64();

        // HEAD 결속 통과 — git push origin main(가드는 판정만 한다, 실제 push는 없다)
        let path = write_merge_seal(&tmp, &seal_now(now, Some(9), &head)).unwrap();
        let allow = run_hook_mode("--guard", &cmd_json_with_cwd("git push origin main", &cwd_s), &env);
        assert_eq!(allow, r#"{"decision":"allow"}"#);
        let allow2 = run_hook_mode("--guard", &cmd_json_with_cwd("gh pr merge 9 --squash", &cwd_s), &env);
        assert_eq!(allow2, r#"{"decision":"allow"}"#);

        // HEAD 불일치 — 봉인 헤드만 다른 별도 봉인을 추가하면 이후 push는 차단된다
        let flip = if head.starts_with('f') { "0" } else { "f" };
        let bad_head = format!("{flip}{}", &head[1..]);
        write_merge_seal(
            &tmp,
            &MergeSeal {
                fork_id: "fk_other".to_string(),
                head_sha: bad_head,
                ..seal_now(now, None, &head)
            },
        )
        .unwrap();
        // 정상 봉인을 제거해 bad만 남긴다(파일명이 fork_id로 구분된다)
        std::fs::remove_file(&path).unwrap();
        let blocked = run_hook_mode("--guard", &cmd_json_with_cwd("git push origin main", &cwd_s), &env);
        assert!(blocked.contains("advisor pass"), "HEAD 불일치 차단: {blocked}");
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn merge_gate_blocks_pr_merge_and_main_push_without_pass() {
        let env = gate_env();
        let tmp = std::env::temp_dir().join(format!("dg-mg-{}", std::process::id()));
        std::fs::create_dir_all(&tmp).unwrap();
        let out = run_hook_mode("--guard", &cmd_json_with_cwd("gh pr merge 837 --squash", tmp.to_str().unwrap()), &env);
        assert!(out.contains("advisor pass"), "pr merge 차단: {out}");
        assert!(out.contains("[Guard]") && out.contains("Fix:"), "2행 가드 형식: {out}");
        let out2 = run_hook_mode("--guard", &cmd_json_with_cwd("git push origin main", tmp.to_str().unwrap()), &env);
        assert!(out2.contains("advisor pass"), "main push 차단: {out2}");
        // 게이트 미설정이면 통과(백워드 호환)
        let off = HookEnv::isolated();
        let out3 = run_hook_mode("--guard", &cmd_json_with_cwd("gh pr merge 837 --squash", tmp.to_str().unwrap()), &off);
        assert_eq!(out3, r#"{"decision":"allow"}"#);
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn merge_gate_allows_feature_push_and_fresh_pass() {
        let env = gate_env();
        let tmp = std::env::temp_dir().join(format!("dg-mg2-{}", std::process::id()));
        let verify = tmp.join(".herdr").join("verify");
        std::fs::create_dir_all(&verify).unwrap();
        // pass 없이 feature push → 통과
        let out = run_hook_mode("--guard", &cmd_json_with_cwd("git push origin feature/rust-port", tmp.to_str().unwrap()), &env);
        assert_eq!(out, r#"{"decision":"allow"}"#);
        // 유효 Merge Seal(PR 838 결속) 발급 직후 머지 → 통과 / .used 표시는 무시
        let seal = seal_now(now_u64(), Some(838), "0123456789abcdef0123456789abcdef01234567");
        let path = write_merge_seal(&tmp, &seal).unwrap();
        assert!(path.to_string_lossy().contains("advisor-pass-fk_test.json"));
        let out2 = run_hook_mode("--guard", &cmd_json_with_cwd("gh pr merge 838 --squash", tmp.to_str().unwrap()), &env);
        assert_eq!(out2, r#"{"decision":"allow"}"#);
        std::fs::rename(&path, verify.join("advisor-pass-fk_test.json.used")).unwrap();
        let out3 = run_hook_mode("--guard", &cmd_json_with_cwd("gh pr merge 838 --squash", tmp.to_str().unwrap()), &env);
        assert!(out3.contains("advisor pass"), ".used 봉인 무시: {out3}");
        std::fs::remove_dir_all(&tmp).ok();
    }

    #[test]
    fn sublead_blocks_merge_by_default_even_without_merge_gate_or_with_pass() {
        let mut env = HookEnv::isolated();
        env.set("HERDR_ROLE", "sublead");
        let tmp = std::env::temp_dir().join(format!("dg-sub-mg-{}", std::process::id()));
        let verify = tmp.join(".herdr").join("verify");
        std::fs::create_dir_all(&verify).unwrap();
        // fresh advisor pass가 있어도 sublead는 머지 금지(READY_PR 핸드오프 전용)
        std::fs::write(verify.join("advisor-pass.json"), "{}").unwrap();
        for cmd in ["gh pr merge 10 --squash", "git push origin main", "git merge feat/x"] {
            let out = run_hook_mode("--guard", &cmd_json_with_cwd(cmd, tmp.to_str().unwrap()), &env);
            assert!(out.contains("sublead merge guard"), "cmd={cmd} out={out}");
        }
        // 피처 브랜치 푸시는 허용
        let allow_out = run_hook_mode(
            "--guard",
            &cmd_json_with_cwd("git push -u origin feat/sublead-track", tmp.to_str().unwrap()),
            &env,
        );
        assert_eq!(allow_out, r#"{"decision":"allow"}"#);
        std::fs::remove_dir_all(&tmp).ok();
    }
}

/// 읽기전용 `run_command` 화이트리스트 (§6.2 — 안전 인자 포함 접두사 매칭).
/// HARNESS-D1 확장: git 읽기 계열(show·rev-parse·ls-files·blame·merge-base,
/// branch는 --show-current/--list만), 빌드·테스트 실행기(cargo·vitest·tsc·pytest·ruff·go),
/// pnpm 체크 스크립트. 실행기는 아래 `dangerous_flags`로 쓰기 플래그를 별도 차단한다.
const READONLY_CMD_PREFIXES: [&str; 30] = [
    "git status",
    "git diff",
    "git log",
    "git show",
    "git rev-parse",
    "git ls-files",
    "git blame",
    "git merge-base",
    "git branch --show-current",
    "git branch --list",
    "node --test",
    "rg",
    "ls",
    "cat",
    "wc",
    "head",
    "tail",
    "cargo test",
    "cargo check",
    "cargo clippy",
    "vitest run",
    "npx vitest run",
    "pnpm exec vitest run",
    "tsc --noEmit",
    "npx tsc --noEmit",
    "pytest",
    "ruff check",
    "go test",
    "pnpm check:fast",
    "pnpm check:impact-plan",
];

/// 변이 토큰 (§6.2 명시 목록 + 자주 쓰이는 쓰기 계열)
const MUTATING_TOKENS: &[&str] = &[
    "rm", "mv", "cp", "chmod", "chown", "chgrp", "tee", "dd", "sed", "npm", "npx", "ln",
    "truncate", "mkfifo", "mknod", "install", "kill", "pkill", "sudo", "su", "mount",
    "umount", "diskutil", "hdiutil", "launchctl", "defaults", "crontab", "brew", "apt",
    "apt-get", "yum", "dnf", "pip", "pip3", "gem", "curl", "wget", "ssh", "scp", "rsync",
    "open", "osascript", "patch", "sqlite3",
];

/// 허용 명령별 금지 플래그 (B1) — 토큰이 플래그와 동일하거나 `플래그=` 접두면 deny.
/// `-c`는 git에서만 위험(rg -c 카운트·wc -c 바이트 수는 무해)하므로 명령별 스코프.
/// HARNESS-D1: cargo·ruff·pytest·vitest·tsc·npx·pnpm 계열의 쓰기 플래그를 추가했다
/// (`--fix`·`--allow-dirty`·`-u` 스냅샷 갱신·`--outDir` 방출·`-y` 즉시 설치 등).
/// HARNESS-D1 R2(P1-1): `pnpm` arm 추가 — 화이트리스트의 `pnpm exec vitest run`은
/// base 토큰이 `vitest`가 아니라 `pnpm`이라 vitest arm을 우회하므로, pnpm 스코프에서
/// vitest·쓰기 계열 플래그(`-u`·`--update`·`--outputFile`·`--outDir`·`--outFile`·
/// `--fix`·`-o`·`--output`·`-w`·`--write`)를 직접 차단한다.
fn dangerous_flags(base: &str) -> &'static [&'static str] {
    match base {
        "git" => &[
            "--output", "-o", "-c", "--ext-diff", "--exec", "--upload-pack", "--pager",
            "--git-dir",
        ],
        "rg" => &["--pre", "--pre-glob"],
        "node" => &[
            "--import", "--require", "-r", "-e", "--eval", "-p", "--print", "--loader",
            "--experimental-loader",
        ],
        "ls" | "cat" | "wc" | "head" | "tail" => &["-o", "--output"],
        "cargo" => &["--fix", "--allow-dirty", "--allow-staged", "--config"],
        "ruff" => &["--fix", "--unsafe-fixes", "--fix-only", "-o", "--output-file"],
        "pytest" => &["-o", "--basetemp"],
        "vitest" => &["-u", "--update", "--outputFile"],
        "tsc" => &["--outDir", "--outFile", "--declarationDir"],
        // npx는 tsc·vitest 허용 계열의 union + npx 고유(-p 패키지 설치·-y 즉시 확인)
        "npx" => &[
            "-u", "--update", "--outputFile", "--outDir", "--outFile", "-p", "--package", "-y",
            "--yes",
        ],
        // pnpm — `pnpm exec vitest run` 뒤에 붙는 쓰기 플래그를 base 스코프에서 차단
        "pnpm" => &[
            "-u", "--update", "--outputFile", "--outDir", "--outFile", "--fix", "-o", "--output",
            "-w", "--write",
        ],
        _ => &[],
    }
}

/// 금지 플래그 판정 — 2글자 짧은 플래그(`-o`·`-c`·`-r`·`-e`·`-p`·`-u`)는 접착 변형
/// (`-o/tmp/x`·`-ccore.editor=evil`·`-e1+1`)까지 차단한다(토큰이 해당 접두로 시작하면 deny).
/// 긴 플래그는 동등·`=` 접두만 본다(예: `--output-format`은 `--output`과 다른 플래그).
fn has_dangerous_flag(base: &str, tokens: &[&str]) -> bool {
    let flags = dangerous_flags(base);
    if flags.is_empty() {
        return false;
    }
    tokens.iter().any(|t| {
        flags.iter().any(|f| {
            if *t == *f {
                return true;
            }
            if f.len() == 2 {
                return t.starts_with(f);
            }
            if *f == "--outputFile" && t.starts_with("--outputFile.") {
                return true;
            }
            t.starts_with(&format!("{f}="))
        })
    })
}

// ---------- 정규식 (지연 컴파일·무예외) ----------

fn re_control_chars() -> &'static regex::Regex {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"[\n\r\x00]").unwrap())
}

fn re_forbidden_shell_chars() -> &'static regex::Regex {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"[|><&;`\n\r\x00]").unwrap())
}

fn re_forbidden_cmd_subst() -> &'static regex::Regex {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"\$\(|\$\{").unwrap())
}

fn re_git_readonly() -> &'static regex::Regex {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    // branch는 --show-current/--list만 허용 — bare `git branch`(생성)·`git branch -D`(삭제)는 차단
    RE.get_or_init(|| {
        regex::Regex::new(
            r"^git\s+(status|diff|log|show|rev-parse|ls-files|blame|merge-base|branch\s+--(show-current|list))(\s|$)",
        )
        .unwrap()
    })
}

fn re_node_test() -> &'static regex::Regex {
    use std::sync::OnceLock;
    static RE: OnceLock<regex::Regex> = OnceLock::new();
    RE.get_or_init(|| regex::Regex::new(r"^node\s+--test(\s|$)").unwrap())
}

// ---------- env 주입 ----------

/// 훅 판정에 필요한 env 스냅숏 — 지도 값을 우선하고(테스트 주입) `inherit`일 때만
/// 실제 프로세스 env로 폴백한다.
#[derive(Debug, Clone, Default)]
pub struct HookEnv {
    vars: BTreeMap<String, String>,
    inherit_process_env: bool,
}

impl HookEnv {
    /// 실제 프로세스 env를 읽는 기본 진입점(운용 경로).
    pub fn from_process() -> Self {
        HookEnv {
            vars: BTreeMap::new(),
            inherit_process_env: true,
        }
    }

    /// 프로세스 env를 절대 참조하지 않는 격리 env(테스트 전용 계약).
    pub fn isolated() -> Self {
        HookEnv {
            vars: BTreeMap::new(),
            inherit_process_env: false,
        }
    }

    pub fn set(&mut self, key: &str, value: &str) -> &mut Self {
        self.vars.insert(key.to_string(), value.to_string());
        self
    }

    pub fn get(&self, key: &str) -> Option<String> {
        if let Some(v) = self.vars.get(key) {
            return Some(v.clone());
        }
        if self.inherit_process_env {
            return std::env::var(key).ok();
        }
        None
    }

    /// `key == value` 비교 — env 플래그 판정(`HERDR_READONLY=1` 등).
    pub fn equals(&self, key: &str, value: &str) -> bool {
        self.get(key).as_deref() == Some(value)
    }
}

// ---------- 판정 결과 ----------

/// guard stdout JSON과 동일한 형태 — `{"decision":"allow"}` 또는
/// `{"decision":"deny","reason":...}`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct GuardDecision {
    pub decision: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl GuardDecision {
    pub fn allow() -> Self {
        GuardDecision {
            decision: "allow",
            reason: None,
        }
    }

    /// 비차단 soft 힌트 — `PreToolUse` protojson 공식 필드(`decision` + `reason`)만 사용한다.
    pub fn allow_with_hint(message: impl Into<String>) -> Self {
        GuardDecision {
            decision: "allow",
            reason: Some(message.into()),
        }
    }

    pub fn deny(reason: impl Into<String>) -> Self {
        GuardDecision {
            decision: "deny",
            reason: Some(reason.into()),
        }
    }

    pub fn is_allow(&self) -> bool {
        self.decision == "allow"
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_else(|_| r#"{"decision":"allow"}"#.to_string())
    }
}

/// npx 좁은 허용 — `npx tsc --noEmit`·`npx vitest run` 두 계열만(정확히 일치하거나 뒤에 공백).
/// 나머지 `npx …`는 전부 MUTATING_TOKENS(`npx`)에서 차단된다.
fn is_npx_readonly_allowed(trimmed: &str) -> bool {
    ["npx tsc --noEmit", "npx vitest run"].iter().any(|p| {
        trimmed == *p || trimmed.starts_with(&format!("{p} "))
    })
}

/// `run_command`·셸 실행 도구용 읽기전용 판정 (§6.2, B1): ① 개행·CR·널바이트는
/// 무조건 즉시 deny(별도 reason), ② 화이트리스트 접두사 매칭 AND 파이프/리다이렉션/
/// 백그라운드/명령 치환/변이 토큰 부재, ③ 허용 명령이라도 쓰기·외부실행 플래그
/// (`--output`·`--pre`·`--import` 등) 포함 시 deny, ④ tsc는 `--noEmit` 토큰 필수일 때만 allow한다.
fn readonly_command_verdict(cmd: &str) -> (bool, Option<&'static str>) {
    if re_control_chars().is_match(cmd) {
        return (false, Some(DENY_MULTILINE_REASON));
    }
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return (false, Some(DENY_NOT_WHITELISTED_REASON));
    }
    if re_forbidden_shell_chars().is_match(trimmed) || re_forbidden_cmd_subst().is_match(trimmed) {
        return (false, Some(DENY_NOT_WHITELISTED_REASON));
    }
    let tokens: Vec<&str> = trimmed.split_whitespace().collect();
    let first = tokens[0];
    let base = first.rsplit('/').next().unwrap_or(first);
    // npx 좁은 우회는 MUTATING_TOKENS 검사보다 먼저 — 딱 두 계열만 변이 토큰 검사를 통과한다
    if !is_npx_readonly_allowed(trimmed) && MUTATING_TOKENS.contains(&base) {
        return (false, Some(DENY_NOT_WHITELISTED_REASON));
    }
    if base == "git" && !re_git_readonly().is_match(trimmed) {
        return (false, Some(DENY_NOT_WHITELISTED_REASON));
    }
    if base == "node" && !re_node_test().is_match(trimmed) {
        return (false, Some(DENY_NOT_WHITELISTED_REASON));
    }
    let prefix_ok = READONLY_CMD_PREFIXES
        .iter()
        .any(|p| trimmed == *p || trimmed.starts_with(&format!("{} ", p)));
    if !prefix_ok {
        return (false, Some(DENY_NOT_WHITELISTED_REASON));
    }
    if has_dangerous_flag(base, &tokens[1..]) {
        return (false, Some(DENY_NOT_WHITELISTED_REASON));
    }
    // tsc 계열은 --noEmit 필수(방출 없는 검사 전용) — 화이트리스트 접두가 이미 강제하지만 이중 방어
    let tsc_like = base == "tsc" || (base == "npx" && trimmed.contains(" tsc "));
    if tsc_like && !tokens.contains(&"--noEmit") {
        return (false, Some(DENY_NOT_WHITELISTED_REASON));
    }
    (true, None)
}

/// JS `String()` 코어션 근사 — 문자열·숫자·불린은 그대로 문자열화, 나머지 객체 계열은
/// `"[object Object]"`. collect의 `String(args.CommandLine ?? ...)` 패리티용.
fn js_string_coerce(v: Option<&Value>) -> String {
    match v {
        None | Some(Value::Null) => String::new(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(_) => "[object Object]".to_string(),
    }
}

/// nullish 병합(`??`) 규칙으로 첫 유효(비-null) 인자 값을 고른다.
fn first_non_null<'a>(args: &'a serde_json::Map<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    for key in keys {
        match args.get(*key) {
            Some(Value::Null) | None => continue,
            some => return some,
        }
    }
    None
}

/// JS `String(undefined)`/`String(null)` 패리티 — dedupe key 조립용.
fn ts_string_id(v: Option<&Value>) -> String {
    match v {
        None => "undefined".to_string(),
        Some(Value::Null) => "null".to_string(),
        Some(Value::String(s)) => s.clone(),
        Some(Value::Number(n)) => n.to_string(),
        Some(Value::Bool(b)) => b.to_string(),
        Some(_) => "[object Object]".to_string(),
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn evidence_session_id(env: &HookEnv) -> String {
    for key in ["HERDR_FORK_ID", "HC_TERMINAL_ID", "CLAUDE_SESSION_ID"] {
        if let Some(v) = env.get(key).map(|v| v.trim().to_string()).filter(|v| !v.is_empty()) {
            return v;
        }
    }
    "unknown".to_string()
}

fn lightweight_project_id(cwd: Option<&str>) -> String {
    let base = cwd
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok());
    let Some(base) = base else {
        return "unknown".to_string();
    };
    let absolute = if base.is_absolute() {
        base
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("/"))
            .join(base)
    };
    let canonical = std::fs::canonicalize(&absolute).unwrap_or(absolute);
    let root = crate::limits::find_repo_root(&canonical).unwrap_or(canonical);
    let root = std::fs::canonicalize(&root).unwrap_or(root);
    let mut root_text = root.to_string_lossy().into_owned();
    if let Some(stripped) = root_text.strip_prefix(r"\\?\") {
        root_text = stripped.to_string();
    }
    let digest = sha256_hex(root_text.as_bytes());
    format!("proj_{}", &digest[..16])
}

struct EvidenceRecorder<'a> {
    env: &'a HookEnv,
    project_id: String,
    session_id: String,
}

impl<'a> EvidenceRecorder<'a> {
    fn new(env: &'a HookEnv, cwd: Option<&str>) -> Self {
        EvidenceRecorder {
            env,
            project_id: lightweight_project_id(cwd),
            session_id: evidence_session_id(env),
        }
    }

    fn record(&self, rule_id: &str, outcome: EvidenceCounterOutcome) {
        let record = EvidenceCounterRecord {
            schema_version: EVIDENCE_COUNTER_SCHEMA_VERSION,
            ts_ms: now_ms(),
            project_id: self.project_id.clone(),
            session_id: self.session_id.clone(),
            rule_id: rule_id.to_string(),
            outcome,
        };
        let _ = record_evidence_counter(self.env, &record);
    }

    fn matched(&self, rule_id: &str) {
        self.record(rule_id, EvidenceCounterOutcome::Matched);
    }

    fn blocked(&self, rule_id: &str) {
        self.record(rule_id, EvidenceCounterOutcome::Blocked);
    }
}

fn is_evidence_log_tamper_command(cmd: &str) -> bool {
    if !cmd.contains(EVIDENCE_LOG_FILE_NAME) {
        return false;
    }
    if cmd.contains('>') {
        return true;
    }
    const WRITEISH: [&str; 24] = [
        "tee", "rm", "mv", "cp", "chmod", "chown", "chgrp", "dd", "sed", "truncate", "install",
        "ln", "patch", "sqlite3", "python", "python3", "perl", "ruby", "node", "sh", "bash", "zsh",
        "powershell", "pwsh",
    ];
    crate::limits::shell_tokens(cmd).iter().any(|token| {
        let base = token.rsplit(['/', '\\']).next().unwrap_or(token);
        WRITEISH.contains(&base)
    })
}

fn truncate_chars(s: &str, max: usize) -> String {
    s.chars().take(max).collect()
}

// ---------- --guard (PreToolUse) ----------

/// PreToolUse 가드 판정. stdin JSON 원문과 env 스냅숏을 받아 allow/deny를 반환한다.
/// - `HERDR_DELEGATE_MODE=hc` → 위임 도구 3종 무조건 deny.
/// - `HERDR_READONLY=1` → **fail-closed**: 파싱 실패·`toolCall`/`name` 누락·내부 오류
///   모두 deny. 쓰기·편집·위임 도구와 비허용 셸 명령을 차단한다.
/// - 어느 플래그도 없으면 항상 allow(비-readonly 세션은 fail-open).
pub fn run_guard(stdin_json: &str, env: &HookEnv) -> GuardDecision {
    let delegate_hc = env.equals("HERDR_DELEGATE_MODE", "hc");
    let readonly_mode = env.equals("HERDR_READONLY", "1");
    let merge_gate = env.equals("HERDR_MERGE_GATE", "1");
    let sublead_mode = env
        .get("HERDR_ROLE")
        .map(|v| v.trim().eq_ignore_ascii_case("sublead"))
        .unwrap_or(false);

    let parsed: Option<Value> = serde_json::from_str(stdin_json).ok();
    let input = match parsed {
        Some(v) if v.is_object() => v,
        _ => {
            // B4: readonly 가드는 fail-closed. 비-readonly 세션은 fail-open(허용).
            return if readonly_mode {
                GuardDecision::deny(FAIL_CLOSED_REASON)
            } else {
                GuardDecision::allow()
            };
        }
    };

    let max_worktrees_env = env.get("DGATE_MAX_WORKTREES");
    let result = guard_logic(
        &input,
        env,
        delegate_hc,
        readonly_mode,
        merge_gate,
        sublead_mode,
        max_worktrees_env.as_deref(),
    );
    match result {
        Some(decision) => decision,
        None => {
            if readonly_mode {
                GuardDecision::deny(FAIL_CLOSED_REASON)
            } else {
                GuardDecision::allow()
            }
        }
    }
}

/// 내부 판정 본체 — `None`은 "내부 예외 상당"(fail-closed/허용 분기로 위임).
fn guard_logic(
    input: &Value,
    env: &HookEnv,
    delegate_hc: bool,
    readonly_mode: bool,
    merge_gate: bool,
    sublead_mode: bool,
    max_worktrees_env: Option<&str>,
) -> Option<GuardDecision> {
    let tool_call = input.get("toolCall").filter(|v| v.is_object());
    let name = tool_call.and_then(|tc| tc.get("name")).and_then(Value::as_str);
    let input_cwd = input
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty());
    let evidence = EvidenceRecorder::new(env, input_cwd);

    // 자원 가드(저장소별 상한 — 모든 세션 적용): worktree 상한 도달 시 `git worktree add` 거부,
    // `.herdr/limits.json`의 writeRoots가 있으면 루트 밖 쓰기 거부. 판정 보류(git 실패 등)는 허용.
    if let Some(n) = name {
        if SHELL_EXEC_TOOL_NAMES.contains(&n) {
            let raw = tool_call
                .and_then(|tc| tc.get("args"))
                .and_then(Value::as_object)
                .and_then(|a| first_non_null(a, &["CommandLine", "command", "cmd"]))
                .and_then(Value::as_str);
            if let Some(cmd) = raw {
                let assessment = resource_guard_detailed(
                    cmd,
                    input_cwd.map(Path::new).unwrap_or(Path::new(".")),
                    max_worktrees_env,
                );
                for rule in &assessment.evaluated_rules {
                    evidence.matched(rule);
                }
                if let Some(rule) = assessment.blocked_rule {
                    evidence.blocked(rule);
                }
                if let Some(d) = assessment.decision {
                    return Some(d);
                }
            }
        }
    }

    if delegate_hc {
        if let Some(n) = name {
            if DELEGATE_DENY_TOOLS.contains(&n) {
                evidence.matched("delegate_channel_guard");
                evidence.blocked("delegate_channel_guard");
                return Some(GuardDecision::deny(DELEGATE_DENY_REASON));
            }
        }
    }

    if readonly_mode {
        let Some(tc) = tool_call else {
            return Some(GuardDecision::deny(FAIL_CLOSED_REASON));
        };
        let Some(n) = name.filter(|s| !s.is_empty()) else {
            return Some(GuardDecision::deny(FAIL_CLOSED_REASON));
        };
        if READONLY_DENY_TOOLS.contains(&n) || READONLY_DENY_TOOL_ALIASES.contains(&n) {
            evidence.matched("readonly_tool_deny");
            evidence.blocked("readonly_tool_deny");
            return Some(GuardDecision::deny(format!(
                "readonly guard: tool \"{}\" is denied",
                n
            )));
        }
        if SHELL_EXEC_TOOL_NAMES.contains(&n) {
            // run_command·bash·shell·exec·powershell 동일 검증 (N-b) — 인자 키도
            // CommandLine/command/cmd 셋 전부 동일하게 취급해 키별 판정 편차를 없앤다(B1).
            let args = tc.get("args").and_then(Value::as_object);
            let raw = args.and_then(|a| first_non_null(a, &["CommandLine", "command", "cmd"]));
            let Some(raw_str) = raw.and_then(Value::as_str) else {
                return Some(GuardDecision::deny(DENY_NOT_WHITELISTED_REASON));
            };
            evidence.matched("readonly_shell_guard");
            let (allowed, reason) = readonly_command_verdict(raw_str);
            if !allowed {
                evidence.blocked("readonly_shell_guard");
            }
            return Some(if allowed {
                GuardDecision::allow()
            } else {
                GuardDecision::deny(reason.unwrap_or(DENY_NOT_WHITELISTED_REASON))
            });
        }
        return Some(GuardDecision::allow());
    }

    // sublead 기본 머지 금지(docs/sublead-design.md 항목 8): HERDR_MERGE_GATE·advisor pass와
    // 무관하게 sublead 세션의 머지·main/master 푸시를 차단한다(완료 신고는 READY_PR 핸드오프).
    if sublead_mode {
        if let (Some(n), Some(tc)) = (name, tool_call) {
            if SHELL_EXEC_TOOL_NAMES.contains(&n) {
                let raw = tc
                    .get("args")
                    .and_then(Value::as_object)
                    .and_then(|a| first_non_null(a, &["CommandLine", "command", "cmd"]))
                    .and_then(Value::as_str);
                if let Some(raw_str) = raw {
                    if is_sublead_merge_command(raw_str) {
                        evidence.matched("sublead_merge_guard");
                        evidence.blocked("sublead_merge_guard");
                        return Some(GuardDecision::deny(
                            "sublead merge guard: sublead 세션은 머지·main/master 푸시 금지 — 완료 보고는 READY_PR 핸드오프로 최상위 리드에 전달하세요",
                        ));
                    }
                }
            }
        }
    }

    // 머지 게이트(완료 관문 집행): 유효한 Merge Seal 없는 병합·발행 명령 차단.
    // 봉인 검증은 명령 인식형 — `gh pr merge <num>`은 PR 번호 결속, main/master push는
    // HEAD 결속(봉인된 head_sha와 현재 HEAD 불일치면 차단).
    if merge_gate {
        if let (Some(n), Some(tc)) = (name, tool_call) {
            if SHELL_EXEC_TOOL_NAMES.contains(&n) {
                let raw = tc
                    .get("args")
                    .and_then(Value::as_object)
                    .and_then(|a| first_non_null(a, &["CommandLine", "command", "cmd"]))
                    .and_then(Value::as_str);
                if let Some(raw_str) = raw {
                    if is_merge_publish_command(raw_str) {
                        evidence.matched("merge_seal_v2");
                        let now = now_ms().max(0) as u64;
                        if let Err(err) = verify_merge_seal_for_command(input_cwd, raw_str, now) {
                            evidence.blocked("merge_seal_v2");
                            return Some(GuardDecision::deny(format!(
                                "[Guard] merge gate: 유효한 advisor pass(Merge Seal) 없음 — {err}\nFix: advisor-g3 완료 관문으로 .herdr/verify/advisor-pass-<fork>.json을 발급한 뒤 재시도 (해제: HERDR_MERGE_GATE 미설정)"
                            )));
                        }
                    }
                }
            }
        }
    }

    if let Some(hint) = maybe_lead_explore_hint(input, env, readonly_mode, sublead_mode) {
        return Some(GuardDecision::allow_with_hint(hint));
    }

    Some(GuardDecision::allow())
}

/// 리드 세션에서 비-`.herdr` 소스/로그 직접 읽기·조회가 임계치(기본 5회/10분)에 도달하면
/// 차단 없이(`decision: "allow"`) `dg explore` 위임 soft 경고를 반환한다. 모든 IO 오류는 fail-open.
fn maybe_lead_explore_hint(
    input: &Value,
    env: &HookEnv,
    readonly_mode: bool,
    sublead_mode: bool,
) -> Option<String> {
    if readonly_mode || sublead_mode || env.equals("DGATE_EXPLORE_WARN", "0") {
        return None;
    }
    if let Some(role) = env.get("HERDR_ROLE") {
        let r = role.trim().to_ascii_lowercase();
        if !r.is_empty() && r != "lead" {
            return None;
        }
    }
    let tc = input.get("toolCall")?.as_object()?;
    let name = tc.get("name").and_then(Value::as_str)?;
    let args = tc.get("args").and_then(Value::as_object);

    // 세션 식별자 + 상태 디렉터리가 모두 확보될 때만 추적(격리 단위 테스트·비세션 호출 무간섭).
    let session_id = input
        .get("conversationId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| env.get("HC_TERMINAL_ID").filter(|s| !s.trim().is_empty()))?;
    let streak_dir = if let Some(custom) = env.get("DGATE_EXPLORE_STREAK_DIR") {
        std::path::PathBuf::from(custom)
    } else {
        let home = env.get("HOME")?;
        std::path::PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("dgate")
            .join("explore-streak")
    };

    enum Action {
        Ignore,
        Reset,
        Count,
    }
    let action = if LEAD_EXPLORE_TOOL_NAMES.contains(&name) {
        let target_path = args
            .and_then(|a| first_non_null(a, &["Path", "path", "file_path", "DirectoryPath", "SearchPath"]))
            .and_then(Value::as_str)
            .unwrap_or("");
        let norm = target_path.replace('\\', "/");
        let is_orchestrator_meta = norm.contains("/.herdr/")
            || norm.starts_with(".herdr/")
            || norm.ends_with("verdict.json")
            || norm.contains("advisor-pass")
            || norm.ends_with("/TODO.md")
            || norm == "TODO.md"
            || norm.ends_with("/PLAN.md");
        if is_orchestrator_meta {
            Action::Ignore
        } else {
            Action::Count
        }
    } else if SHELL_EXEC_TOOL_NAMES.contains(&name) {
        let cmd = args
            .and_then(|a| first_non_null(a, &["CommandLine", "command", "cmd"]))
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if cmd.is_empty() {
            Action::Ignore
        } else if cmd.contains("dg explore")
            || cmd.contains("hc run")
            || cmd.contains("dg dispatch")
            || cmd.contains("dg pipeline")
        {
            Action::Reset
        } else if cmd.starts_with("hc ") || cmd.starts_with("dg ") || cmd.starts_with("dgate ") {
            Action::Ignore
        } else {
            const INSPECT_PREFIXES: [&str; 14] = [
                "rg ",
                "grep ",
                "find ",
                "ls ",
                "wc ",
                "cat ",
                "head ",
                "tail ",
                "sed -n",
                "git log",
                "git diff",
                "git show",
                "gh run view",
                "gh pr view",
            ];
            if INSPECT_PREFIXES
                .iter()
                .any(|p| cmd.starts_with(p) || cmd.contains(&format!("| {p}")))
            {
                Action::Count
            } else {
                Action::Ignore
            }
        }
    } else {
        Action::Ignore
    };

    if matches!(action, Action::Ignore) {
        return None;
    }

    let safe_key: String = session_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(64)
        .collect();
    let state_path = streak_dir.join(format!("{safe_key}.json"));
    let now = now_ms();

    if matches!(action, Action::Reset) {
        let _ = std::fs::remove_file(&state_path);
        return None;
    }

    let threshold = env
        .get("DGATE_EXPLORE_WARN_THRESHOLD")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(DEFAULT_LEAD_EXPLORE_WARN_THRESHOLD)
        .clamp(2, 50);

    let (prev_count, prev_ts) = std::fs::read_to_string(&state_path)
        .ok()
        .and_then(|raw| serde_json::from_str::<Value>(&raw).ok())
        .map(|v| {
            (
                v.get("count").and_then(Value::as_u64).unwrap_or(0) as u32,
                v.get("ts").and_then(Value::as_i64).unwrap_or(0),
            )
        })
        .unwrap_or((0, 0));

    let next_count = if now.saturating_sub(prev_ts) <= LEAD_EXPLORE_WINDOW_MS {
        prev_count.saturating_add(1)
    } else {
        1
    };

    if std::fs::create_dir_all(&streak_dir).is_ok() {
        let body = serde_json::json!({ "count": next_count, "ts": now }).to_string();
        let _ = std::fs::write(&state_path, body);
    }

    if next_count >= threshold && next_count % threshold == 0 {
        Some(format!(
            "[dgate 탐색 위임 권고] 리드가 직접 읽기·조회 도구를 연속 {next_count}회 실행 중입니다. 파일 3개 이상 조사·코드 구조 파악·CI/로그 분석은 리드 대신 `dg explore \"<조사 범위>\"`(병렬 시 `--bg`)로 경량 explore 워커에 위임하세요. (해제: DGATE_EXPLORE_WARN=0)"
        ))
    } else {
        None
    }
}

struct ResourceGuardAssessment {
    decision: Option<GuardDecision>,
    evaluated_rules: Vec<&'static str>,
    blocked_rule: Option<&'static str>,
}

fn resource_guard_detailed(cmd: &str, cwd: &Path, max_worktrees_env: Option<&str>) -> ResourceGuardAssessment {
    let mut evaluated_rules: Vec<&'static str> = Vec::new();
    if is_evidence_log_tamper_command(cmd) {
        evaluated_rules.push("evidence_log_write_guard");
        return ResourceGuardAssessment {
            decision: Some(GuardDecision::deny(
                "resource guard: evidence counter ledger write/tamper denied — evidence-counters.jsonl은 dgate만 append합니다",
            )),
            evaluated_rules,
            blocked_rule: Some("evidence_log_write_guard"),
        };
    }

    // 루트 판정과 같은 기준으로 cwd를 절대경로화한다(상대 cwd면 루트 안 파일도 밖으로 보일 수 있다).
    let cwd = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let cwd = cwd.as_path();
    let rl = crate::limits::load_for_cwd(cwd, max_worktrees_env);
    if crate::limits::is_worktree_add_command(cmd) {
        evaluated_rules.push("worktree_limit");
        if let Some(n) = crate::limits::count_extra_worktrees(&rl.repo_root) {
            if n >= rl.limits.max_worktrees as usize {
                return ResourceGuardAssessment {
                    decision: Some(GuardDecision::deny(format!(
                        "resource guard: worktree 상한 도달 ({n}/{} in {}) — 기존 worktree를 dg worktree remove --worktree <경로>로 정리한 뒤 재시도하거나 리드에게 정리를 요청하세요. 상한은 .herdr/limits.json maxWorktrees 또는 DGATE_MAX_WORKTREES로 바꿉니다",
                        rl.limits.max_worktrees,
                        rl.repo_root.display()
                    ))),
                    evaluated_rules,
                    blocked_rule: Some("worktree_limit"),
                };
            }
        }
    }
    if let Some(raw_roots) = &rl.limits.write_roots {
        evaluated_rules.push("scope_write_root");
        let roots = crate::limits::resolve_write_roots(&rl.repo_root, raw_roots);
        let outside = crate::limits::writes_outside_roots(cmd, cwd, &roots);
        if !outside.is_empty() {
            return ResourceGuardAssessment {
                decision: Some(GuardDecision::deny(format!(
                    "resource guard: 저장소 쓰기 루트 밖에 쓰려 합니다 ({}) — .herdr/limits.json writeRoots 안에서만 쓰세요. 바깥 파일이 필요하면 리드에게 요청하세요",
                    outside.iter().map(String::as_str).collect::<Vec<_>>().join(", ")
                ))),
                evaluated_rules,
                blocked_rule: Some("scope_write_root"),
            };
        }
    }
    ResourceGuardAssessment {
        decision: None,
        evaluated_rules,
        blocked_rule: None,
    }
}

/// 자원 가드 본체 — `Some(deny)`만 반환(허용은 `None`). 저장소 루트를 못 찾으면 쓰기 루트 검사는
/// 건너뛰고 worktree 상한만 기본값으로 적용한다.
pub fn resource_guard(cmd: &str, cwd: &Path, max_worktrees_env: Option<&str>) -> Option<GuardDecision> {
    resource_guard_detailed(cmd, cwd, max_worktrees_env).decision
}

// ---------- --collect (PostToolUse, fail-open) ----------

/// PostToolUse 수집 — 항상 `{}`(빈 JSON 객체)를 반환한다(fail-open 계약).
/// DB 기록은 `HERDR_DB_WRITE == "1"` AND `DECISION_READONLY != "1"`일 때만 수행하고,
/// 자기 호출(dg.ts/dg-hook.ts 경로 포함)은 기록하지 않는다(B6).
/// 비표준 위치의 체크박스 TODO 파일이 새로 쓰이면 `.herdr/todo-path`를 자동 등록한다(fail-open).
/// 어떤 파싱 실패·DB 오류가 나더라도 절대 패닉하지 않는다.
pub fn run_collect(stdin_json: &str, env: &HookEnv) -> Value {
    let _ = maybe_auto_register_todo_from_collect(stdin_json, env);
    let _ = collect_inner(stdin_json, env);
    serde_json::json!({})
}

const TODO_WRITE_TOOL_NAMES: [&str; 8] = [
    "write_file",
    "edit_file",
    "Write",
    "Edit",
    "write",
    "edit",
    "replace_file_content",
    "multi_replace_file_content",
];

fn maybe_auto_register_todo_from_collect(stdin_json: &str, env: &HookEnv) -> Option<String> {
    if env.equals("DECISION_READONLY", "1")
        || env.equals("HERDR_READONLY", "1")
        || env.equals("DGATE_TODO_AUTO_REGISTER", "0")
    {
        return None;
    }
    let input: Value = serde_json::from_str(stdin_json).ok()?;
    let error_v = input.get("error");
    if !matches!(error_v, None | Some(Value::Null) | Some(Value::Bool(false))) {
        return None;
    }
    let tool_call = input.get("toolCall")?.as_object()?;
    let tool_name = tool_call.get("name").and_then(Value::as_str)?;
    if !TODO_WRITE_TOOL_NAMES.contains(&tool_name) {
        return None;
    }
    let args = tool_call.get("args").and_then(Value::as_object)?;
    let raw_path = first_non_null(
        args,
        &[
            "Path",
            "path",
            "file_path",
            "filePath",
            "target_file",
            "targetFile",
            "TargetFile",
        ],
    )
    .and_then(Value::as_str)
    .map(str::trim)
    .filter(|s| !s.is_empty())?;

    let target = Path::new(raw_path);
    let cwd_path = input
        .get("cwd")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(Path::new);
    // 실제 .git 또는 .herdr 루트가 확인된 저장소에서만 자동 등록한다(임시 디렉터리 오염 방지).
    let repo_root = target
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && target.is_absolute())
        .and_then(crate::limits::find_repo_root)
        .or_else(|| cwd_path.and_then(crate::limits::find_repo_root))?;
    crate::task_progress::maybe_auto_register_todo_location(&repo_root, target)
}

fn collect_inner(stdin_json: &str, env: &HookEnv) -> Result<(), String> {
    if !env.equals("HERDR_DB_WRITE", "1") || env.equals("DECISION_READONLY", "1") {
        return Ok(());
    }
    let input: Value = serde_json::from_str(stdin_json).map_err(|e| e.to_string())?;
    if !input.is_object() {
        return Ok(());
    }
    let tool_call = input.get("toolCall").and_then(Value::as_object);
    let Some(tool_name) = tool_call
        .and_then(|tc| tc.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    else {
        return Ok(());
    };
    let args = tool_call
        .and_then(|tc| tc.get("args"))
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let command_line = redact_secrets(&js_string_coerce(first_non_null(
        &args,
        &["CommandLine", "command"],
    )));

    // B6 자기 호출 제외: commandLine뿐 아니라 path 계열 인자에 dg.ts/dg-hook.ts가
    // 들어도 기록하지 않는다(파일 읽기 자체가 자기 호출인 케이스).
    let mut self_parts: Vec<String> = vec![tool_name.to_string(), command_line.clone()];
    for key in ["path", "file_path", "filePath", "target_file", "targetFile"] {
        if let Some(Value::String(s)) = args.get(key) {
            self_parts.push(s.clone());
        }
    }
    if is_self_invocation(&self_parts.join(" ")) {
        return Ok(());
    }

    let conv_id = input.get("conversationId").and_then(Value::as_str);
    // pi EDG / codemode 중첩 도구 호출 표식: `decision_events.cause`는 11종 enum CHECK 제약이 있으므로
    // 제약 없는 `dedupe_key` 접두(`hook:nested:...`)로 분류·통계 간섭 없이 보존한다(Zero-Migration Phase 1).
    let is_nested = input
        .get("parentToolCallId")
        .or_else(|| tool_call.and_then(|tc| tc.get("parentToolCallId")))
        .and_then(Value::as_str)
        .map(str::trim)
        .is_some_and(|s| !s.is_empty())
        || input.get("isNested").and_then(Value::as_bool) == Some(true);
    let tc_id = ts_string_id(tool_call.and_then(|tc| tc.get("id")));
    let dedupe_key = if is_nested {
        format!("hook:nested:{}:{}", conv_id.unwrap_or("null"), tc_id)
    } else {
        format!("hook:{}:{}", conv_id.unwrap_or("null"), tc_id)
    };
    let cwd = input
        .get("cwd")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| {
            std::env::current_dir()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|_| ".".to_string())
        });
    let identity = resolve_project_identity(Path::new(&cwd));
    // 재시도 표식 — 호출자(확장·훅)가 직전 실패 후 재호출로 판정하면 retry_or_abort 계약으로 정규화
    let is_retry = input.get("isRetry").and_then(Value::as_bool);
    let (route, tool_class) = classify_tool(tool_name, is_retry.unwrap_or(false));

    // ok: error 필드 부재·null·false → 성공. 문자열·객체는 리댁션 후 400자 스니펫.
    let error_v = input.get("error");
    let ok = matches!(error_v, None | Some(Value::Null) | Some(Value::Bool(false)));
    let error_snippet: Option<String> = match error_v {
        None | Some(Value::Null) | Some(Value::Bool(false)) => None,
        Some(Value::String(s)) => Some(truncate_chars(&redact_secrets(s), 400)),
        Some(other) => serde_json::to_string(other)
            .ok()
            .map(|t| truncate_chars(&redact_secrets(&t), 400)),
    };
    let step = input
        .get("stepIdx")
        .and_then(Value::as_f64)
        .map(|f| f as i64);

    // 훅 busy_timeout=250ms — 3s 훅 타임아웃 내 즉시 폴백(§3.2/N1)
    let db_path = ["DGATE_DB_PATH", "DECISION_ORCHESTRATOR_DB_PATH", "GEMINI_TRICK_DB_PATH"]
        .iter()
        .find_map(|k| env.get(k).filter(|v| !v.trim().is_empty()));
    let db = open_db_safe(
        db_path.as_deref(),
        OpenDbOptions {
            read_only: false,
            busy_timeout_ms: Some(250),
        },
    );
    let Some(db) = db else {
        return Ok(());
    };

    let record_result = record_tool_outcome(
        &db,
        &RecordInput {
            project_id: &identity.project_id,
            project_label: &identity.project_label,
            route,
            tool_class: &tool_class,
            tool_name,
            ok,
            weight: Some(1.0),
            is_retry,
            conversation_id: conv_id,
            step,
            target_hash: None,
            error_snippet: error_snippet.as_deref(),
            source: Some(EventSource::Hook),
            dedupe_key: Some(&dedupe_key),
            fork_id: None,
            command_line: Some(&command_line),
            cause: None,
            record_stats: None,
            input_tokens: None,
            output_tokens: None,
            cache_read_tokens: None,
            cache_write_tokens: None,
            cost_usd: None,
            cost_status: None,
            now_ms: Some(now_ms()),
        },
    );
    // record_tool_outcome 내부에서 오류가 나도 위 커버리지 표지는 시도한다(fail-open).

    if let Some(cid) = conv_id {
        // markHookCoverage(§5.2): transcriptMapper 중복 쓰기 금지 표지.
        // ON CONFLICT 시 session_consec_err를 덮어쓰지 않는다(TS 원문 계약).
        let now = now_ms();
        let _ = db.execute(
            "INSERT INTO session_cursor
               (conversation_id, project_id, has_hook_coverage, session_consec_err, updated_at_ms)
             VALUES (?1, ?2, 1, 0, ?3)
             ON CONFLICT(conversation_id) DO UPDATE SET has_hook_coverage = 1, updated_at_ms = ?4",
            rusqlite::params![cid, identity.project_id, now, now],
        );
    }
    let _ = record_result;
    Ok(())
}

/// CLI 진입 편의 — `--guard`·`--collect`·미지정 모드를 dispatch하고 stdout JSON
/// 문자열을 반환한다(미지정 모드는 가드 경로가 아니므로 fail-open `{}`).
pub fn run_hook_mode(mode: &str, stdin_json: &str, env: &HookEnv) -> String {
    match mode {
        "--guard" => run_guard(stdin_json, env).to_json(),
        "--collect" => run_collect(stdin_json, env).to_string(),
        _ => "{}".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testutil::{env_lock, temp_dir};
    use std::sync::MutexGuard;

    fn ro_env() -> HookEnv {
        let mut e = HookEnv::isolated();
        e.set("HERDR_READONLY", "1");
        e
    }

    fn plain_env() -> HookEnv {
        HookEnv::isolated()
    }

    fn tool_json(name: &str, args: serde_json::Value) -> String {
        serde_json::json!({ "toolCall": { "id": "t1", "name": name, "args": args } }).to_string()
    }

    fn run_cmd_json(cmd: &str) -> String {
        tool_json("run_command", serde_json::json!({ "CommandLine": cmd }))
    }

    // ---------- guard: 기본·위임 채널 ----------

    #[test]
    fn guard_allows_everything_when_no_env_flags() {
        let env = plain_env();
        assert!(run_guard(&tool_json("write_file", serde_json::json!({})), &env).is_allow());
        assert!(run_guard(&tool_json("invoke_subagent", serde_json::json!({})), &env).is_allow());
        // 파싱 실패·빈 stdin도 비-readonly 세션은 fail-open
        assert!(run_guard("not json", &env).is_allow());
        assert!(run_guard("", &env).is_allow());
        assert!(run_guard("123", &env).is_allow()); // 객체 아님
        assert!(run_guard("[1,2]", &env).is_allow());
    }

    #[test]
    fn guard_delegate_mode_denies_delegation_tools_only() {
        let mut env = HookEnv::isolated();
        env.set("HERDR_DELEGATE_MODE", "hc");
        for tool in ["invoke_subagent", "manage_subagents", "swarm"] {
            let d = run_guard(&tool_json(tool, serde_json::json!({})), &env);
            assert!(!d.is_allow());
            assert_eq!(d.reason.as_deref(), Some(DELEGATE_DENY_REASON));
        }
        // 위임 외 도구는 통과
        assert!(run_guard(&tool_json("write_file", serde_json::json!({})), &env).is_allow());
        assert!(run_guard(&run_cmd_json("rg foo"), &env).is_allow());
    }

    #[test]
    fn resource_guard_denies_worktree_add_at_cap_via_env_override() {
        // 이 저장소 자체로 상한 0을 주면 worktree add가 거부된다(실 git 호출, 읽기 전용)
        let cwd = std::env::current_dir().unwrap();
        let d = resource_guard("git worktree add /tmp/dg-rg-test -b x", &cwd, Some("0"));
        assert!(d.as_ref().map(|d| !d.is_allow()).unwrap_or(false), "{d:?}");
        let d = resource_guard("git worktree list", &cwd, Some("0"));
        assert!(d.is_none());
        let d = resource_guard("echo hi > /tmp/ok.txt", &cwd, Some("0"));
        assert!(d.is_none(), "writeRoots 미설정이면 쓰기 검사 끔: {d:?}");
    }

    #[test]
    fn resource_guard_denies_writes_outside_configured_roots() {
        let dir = std::env::temp_dir().join(format!("dg-rg-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join(".herdr")).unwrap();
        std::fs::write(dir.join(".herdr/limits.json"), r#"{"writeRoots":["."]}"#).unwrap();
        let cwd = dir.join("sub");
        std::fs::create_dir_all(&cwd).unwrap();
        let d = resource_guard("echo x > /Users/nobody/outside.txt", &cwd, None);
        assert!(d.as_ref().map(|d| d.reason.as_deref().unwrap_or("").contains("쓰기 루트 밖")).unwrap_or(false), "{d:?}");
        assert!(resource_guard("echo x > inside.txt", &cwd, None).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guard_delegate_mode_other_value_is_inert() {
        let mut env = HookEnv::isolated();
        env.set("HERDR_DELEGATE_MODE", "subagent");
        assert!(run_guard(&tool_json("invoke_subagent", serde_json::json!({})), &env).is_allow());
    }

    // ---------- guard: readonly fail-closed ----------

    #[test]
    fn guard_readonly_fail_closed_on_invalid_json() {
        let env = ro_env();
        for bad in ["not json", "", "null", "[1]", "\"str\"", "42"] {
            let d = run_guard(bad, &env);
            assert!(!d.is_allow(), "input={:?}", bad);
            assert_eq!(d.reason.as_deref(), Some(FAIL_CLOSED_REASON));
        }
    }

    #[test]
    fn guard_readonly_fail_closed_on_missing_tool_call_or_name() {
        let env = ro_env();
        for input in [
            serde_json::json!({}).to_string(),
            serde_json::json!({ "toolCall": null }).to_string(),
            serde_json::json!({ "toolCall": {} }).to_string(),
            serde_json::json!({ "toolCall": { "id": 1 } }).to_string(),
            serde_json::json!({ "toolCall": { "name": "" } }).to_string(),
            serde_json::json!({ "toolCall": { "name": 123 } }).to_string(),
        ] {
            let d = run_guard(&input, &env);
            assert!(!d.is_allow(), "input={}", input);
            assert_eq!(d.reason.as_deref(), Some(FAIL_CLOSED_REASON));
        }
    }

    #[test]
    fn guard_readonly_denies_write_and_delegate_tools() {
        let env = ro_env();
        for tool in READONLY_DENY_TOOLS {
            let d = run_guard(&tool_json(tool, serde_json::json!({})), &env);
            assert!(!d.is_allow(), "{}", tool);
            assert_eq!(
                d.reason.as_deref(),
                Some(format!("readonly guard: tool \"{}\" is denied", tool).as_str())
            );
        }
        // 별칭(소문자 write·edit 포함)
        for tool in READONLY_DENY_TOOL_ALIASES {
            let d = run_guard(&tool_json(tool, serde_json::json!({})), &env);
            assert!(!d.is_allow(), "{}", tool);
        }
    }

    #[test]
    fn guard_readonly_allows_read_tools() {
        let env = ro_env();
        assert!(run_guard(&tool_json("read_file", serde_json::json!({ "path": "a" })), &env).is_allow());
        assert!(run_guard(&tool_json("grep_search", serde_json::json!({})), &env).is_allow());
        assert!(run_guard(&tool_json("ask_question", serde_json::json!({})), &env).is_allow());
    }

    // ---------- guard: readonly 셸 명령 검증 ----------

    #[test]
    fn guard_readonly_allows_whitelisted_commands() {
        let env = ro_env();
        for cmd in [
            "git status",
            "git diff --stat",
            "git log -1",
            "node --test tests/",
            "rg pattern src/",
            "ls",
            "ls -la",
            "cat file.txt",
            "wc -l x",
            "head -5 y",
            "tail -3 z",
        ] {
            let d = run_guard(&run_cmd_json(cmd), &env);
            assert!(d.is_allow(), "cmd={:?} reason={:?}", cmd, d.reason);
        }
    }

    #[test]
    fn guard_readonly_allows_expanded_whitelist() {
        let env = ro_env();
        for cmd in [
            "git show HEAD",
            "git rev-parse --git-common-dir",
            "git ls-files",
            "git blame src/a.rs",
            "git merge-base HEAD origin/main",
            "git branch --show-current",
            "git branch --list",
            "cargo test -p dgate-core",
            "cargo check",
            "cargo clippy --all-targets",
            "vitest run",
            "npx vitest run",
            "pnpm exec vitest run",
            "tsc --noEmit",
            "tsc --noEmit --strict",
            "npx tsc --noEmit",
            "npx tsc --noEmit --strict",
            "pytest",
            "ruff check .",
            "go test ./...",
            "pnpm check:fast",
            "pnpm check:impact-plan",
        ] {
            let d = run_guard(&run_cmd_json(cmd), &env);
            assert!(d.is_allow(), "cmd={:?} reason={:?}", cmd, d.reason);
        }
    }

    #[test]
    fn guard_readonly_denies_bare_and_mutating_git_branch() {
        let env = ro_env();
        // bare `git branch`(생성)·삭제·체크아웃·스태시 — 전부 차단
        for cmd in [
            "git branch",
            "git branch new-branch",
            "git branch -D feat/x",
            "git checkout feat/x",
            "git stash",
            "git clean -fd",
        ] {
            let d = run_guard(&run_cmd_json(cmd), &env);
            assert!(!d.is_allow(), "cmd={:?}", cmd);
            assert_eq!(d.reason.as_deref(), Some(DENY_NOT_WHITELISTED_REASON), "cmd={:?}", cmd);
        }
    }

    #[test]
    fn guard_readonly_npx_narrow_bypass_only() {
        let env = ro_env();
        // 좁은 npx 우회 — 딱 두 계열만 통과
        assert!(run_guard(&run_cmd_json("npx tsc --noEmit"), &env).is_allow());
        assert!(run_guard(&run_cmd_json("npx tsc --noEmit --strict"), &env).is_allow());
        assert!(run_guard(&run_cmd_json("npx vitest run"), &env).is_allow());
        assert!(run_guard(&run_cmd_json("npx vitest run src/a.test.ts"), &env).is_allow());
        // 나머지 npx/npm — 전부 차단(패키지 설치·임의 실행)
        for cmd in [
            "npx",
            "npx eslint .",
            "npx create-react-app x",
            "npx http-server",
            "npm install",
            "npm run build",
        ] {
            let d = run_guard(&run_cmd_json(cmd), &env);
            assert!(!d.is_allow(), "cmd={:?}", cmd);
            assert_eq!(d.reason.as_deref(), Some(DENY_NOT_WHITELISTED_REASON), "cmd={:?}", cmd);
        }
    }

    #[test]
    fn guard_readonly_denies_new_dangerous_flags_on_runner_commands() {
        let env = ro_env();
        for cmd in [
            // cargo — 자동 수정·오염 상태 허용·설정 주입
            "cargo clippy --fix",
            "cargo fix",
            "cargo test --allow-dirty",
            "cargo check --allow-staged",
            "cargo test --config net.git-fetch-with-cli=true",
            // ruff — 자동 수정·출력 리다이렉트
            "ruff check --fix .",
            "ruff check --unsafe-fixes .",
            "ruff check --fix-only .",
            "ruff check -o /tmp/report.json .",
            "ruff check --output-file /tmp/r.json .",
            // pytest — ini 오버라이드·베이스 임시 디렉터리
            "pytest -o cache_dir=/tmp/evil",
            "pytest --basetemp /tmp/evil",
            // vitest — 스냅샷 갱신·출력 파일
            "vitest run -u",
            "vitest run --update",
            "vitest run --outputFile /tmp/o.json",
            "npx vitest run -u",
            // tsc/npx — 방출 디렉터리·패키지 즉시 설치
            "tsc --noEmit --outDir dist",
            "npx tsc --noEmit --outDir dist",
            "npx tsc --noEmit -p evil-pkg",
            "npx tsc --noEmit -y",
            // npx vitest 계열 위험 플래그
            "npx vitest run --update",
            "npx vitest run --outputFile /tmp/o.json",
        ] {
            let d = run_guard(&run_cmd_json(cmd), &env);
            assert!(!d.is_allow(), "cmd={:?}", cmd);
            assert_eq!(d.reason.as_deref(), Some(DENY_NOT_WHITELISTED_REASON), "cmd={:?}", cmd);
        }
    }

    #[test]
    fn guard_readonly_denies_pnpm_exec_vitest_write_flags() {
        let env = ro_env();
        // P1-1 — `pnpm exec vitest run`의 base 토큰은 `pnpm`이라 vitest arm을 우회할 수
        // 있었다. pnpm arm이 쓰기 플래그를 직접 차단한다(스냅샷 갱신·출력 파일·방출·수정).
        for cmd in [
            "pnpm exec vitest run -u",
            "pnpm exec vitest run --update",
            "pnpm exec vitest run --outputFile=x",
            "pnpm exec vitest run --outputFile /tmp/o.json",
            "pnpm exec vitest run --outDir dist",
            "pnpm exec vitest run --outFile dist/x.js",
            "pnpm exec vitest run --fix",
            "pnpm exec vitest run -o /tmp/o.json",
            "pnpm exec vitest run --output /tmp/o.json",
            "pnpm exec vitest run -w",
            "pnpm exec vitest run --write",
        ] {
            let d = run_guard(&run_cmd_json(cmd), &env);
            assert!(!d.is_allow(), "cmd={:?}", cmd);
            assert_eq!(d.reason.as_deref(), Some(DENY_NOT_WHITELISTED_REASON), "cmd={:?}", cmd);
        }
        // 안전한 실행 인자·체크 스크립트 플래그는 여전히 허용
        assert!(run_guard(&run_cmd_json("pnpm exec vitest run foo.test.ts"), &env).is_allow());
        assert!(run_guard(&run_cmd_json("pnpm check:fast --json"), &env).is_allow());
        assert!(run_guard(&run_cmd_json("pnpm check:impact-plan"), &env).is_allow());
    }

    #[test]
    fn guard_readonly_denies_short_flag_glue_variants() {
        let env = ro_env();
        // 2글자 짧은 플래그 접착 — `-o/tmp/x`·`-ccore.editor=evil`·`-e1+1`·`-o/tmp/evil`
        for cmd in [
            "git log -o/tmp/x",
            "git log -ccore.editor=evil",
            "git log --output=/tmp/x",
            "node --test -e1+1",
            "node --test -rprocess.binding",
            "pytest -o/tmp/evil",
            "ruff check -o/tmp/report.json .",
        ] {
            let d = run_guard(&run_cmd_json(cmd), &env);
            assert!(!d.is_allow(), "cmd={:?}", cmd);
            assert_eq!(d.reason.as_deref(), Some(DENY_NOT_WHITELISTED_REASON), "cmd={:?}", cmd);
        }
        // 무해한 유사 토큰은 여전히 통과(긴 플래그와 짧은 플래그는 다르다)
        assert!(run_guard(&run_cmd_json("git log --oneline"), &env).is_allow());
        assert!(run_guard(&run_cmd_json("rg -c pattern file"), &env).is_allow());
        assert!(run_guard(&run_cmd_json("wc -c file"), &env).is_allow());
        assert!(run_guard(&run_cmd_json("pytest -k unit"), &env).is_allow());
        assert!(run_guard(&run_cmd_json("go test -run TestX ./..."), &env).is_allow());
    }

    #[test]
    fn guard_readonly_denies_non_whitelisted_commands() {
        let env = ro_env();
        for cmd in [
            "npm install",
            "rm -rf /",
            "echo hi",
            "python script.py",
            "git push",
            "git commit -m x",
            "node script.js",
            "find . -name x",
        ] {
            let d = run_guard(&run_cmd_json(cmd), &env);
            assert!(!d.is_allow(), "cmd={:?}", cmd);
            assert_eq!(d.reason.as_deref(), Some(DENY_NOT_WHITELISTED_REASON));
        }
    }

    #[test]
    fn guard_readonly_multiline_and_control_chars_get_dedicated_reason() {
        let env = ro_env();
        for cmd in ["git status\nrm -rf /", "ls\rcat", "ls\0x"] {
            let d = run_guard(&run_cmd_json(cmd), &env);
            assert!(!d.is_allow());
            assert_eq!(d.reason.as_deref(), Some(DENY_MULTILINE_REASON), "cmd={:?}", cmd);
        }
    }

    #[test]
    fn guard_readonly_denies_shell_metacharacters_and_substitution() {
        let env = ro_env();
        for cmd in [
            "cat a | wc -l",
            "ls > out",
            "cat a < in",
            "ls & bg",
            "ls; pwd",
            "echo `whoami`",
            "echo $(whoami)",
            "echo ${HOME}",
            "git status &",
        ] {
            let d = run_guard(&run_cmd_json(cmd), &env);
            assert!(!d.is_allow(), "cmd={:?}", cmd);
            assert_eq!(d.reason.as_deref(), Some(DENY_NOT_WHITELISTED_REASON));
        }
    }

    #[test]
    fn guard_readonly_denies_dangerous_flags_on_allowed_commands() {
        let env = ro_env();
        for cmd in [
            "git log --output=/tmp/x",
            "git log -o file",
            "git -c x=y log",
            "git log --exec=evil",
            "git log --upload-pack=/tmp/evil",
            "git log --pager=evil",
            "git log --git-dir=/evil",
            "rg --pre=evil pattern",
            "rg --pre-glob=* pattern",
            "node --test --import=evil.js",
            "node --test -r evil.js",
            "node --test -e code",
            "node --test --eval code",
            "node --test -p x",
            "node --test --loader x",
            "ls -o out",
            "ls --output=out",
            "cat -o x",
            "wc --output=x",
            "head -o x",
            "tail --output=x",
        ] {
            let d = run_guard(&run_cmd_json(cmd), &env);
            assert!(!d.is_allow(), "cmd={:?}", cmd);
            assert_eq!(d.reason.as_deref(), Some(DENY_NOT_WHITELISTED_REASON));
        }
        // 플래그= 접두 형태도 차단
        assert!(!run_guard(&run_cmd_json("git log --output=/x"), &env).is_allow());
        // 무해한 유사 플래그는 통과(rg -c 카운트·wc -c 바이트)
        assert!(run_guard(&run_cmd_json("rg -c pattern file"), &env).is_allow());
        assert!(run_guard(&run_cmd_json("wc -c file"), &env).is_allow());
    }

    #[test]
    fn guard_readonly_base_token_mutation_via_path_is_caught() {
        let env = ro_env();
        // /usr/bin/rm 처럼 경로로 감싼 변이 토큰도 basename으로 잡는다
        let d = run_guard(&run_cmd_json("/usr/bin/rm -rf /tmp/x"), &env);
        assert!(!d.is_allow());
        // 절대경로 git도 ^git\s+ 앵커 규칙 밖 — not whitelisted(TS 원문 계약 동일)
        let d2 = run_guard(&run_cmd_json("/usr/bin/git status"), &env);
        assert!(!d2.is_allow());
        assert_eq!(d2.reason.as_deref(), Some(DENY_NOT_WHITELISTED_REASON));
    }

    #[test]
    fn guard_readonly_shell_alias_tools_share_command_validation() {
        let env = ro_env();
        for tool in ["bash", "shell", "exec", "powershell"] {
            assert!(
                run_guard(&tool_json(tool, serde_json::json!({ "command": "git status" })), &env).is_allow(),
                "{}",
                tool
            );
            assert!(!run_guard(&tool_json(tool, serde_json::json!({ "command": "npm i" })), &env).is_allow());
            assert!(
                !run_guard(&tool_json(tool, serde_json::json!({ "CommandLine": "npm i" })), &env).is_allow()
            );
            assert!(!run_guard(&tool_json(tool, serde_json::json!({ "cmd": "npm i" })), &env).is_allow());
        }
    }

    #[test]
    fn guard_readonly_shell_tool_with_non_string_command_denies() {
        let env = ro_env();
        for args in [
            serde_json::json!({}),
            serde_json::json!({ "CommandLine": 123 }),
            serde_json::json!({ "command": null, "cmd": null }),
            serde_json::json!({ "CommandLine": ["ls"] }),
        ] {
            let label = args.to_string();
            let d = run_guard(&tool_json("run_command", args), &env);
            assert!(!d.is_allow(), "args={}", label);
            assert_eq!(d.reason.as_deref(), Some(DENY_NOT_WHITELISTED_REASON));
        }
        // null 병합: CommandLine이 null이면 command로 폴백
        let d = run_guard(
            &tool_json("run_command", serde_json::json!({ "CommandLine": null, "command": "ls" })),
            &env,
        );
        assert!(d.is_allow());
    }

    #[test]
    fn guard_isolated_env_never_leaks_process_env() {
        // 프로세스 env에 HERDR_READONLY가 있어도 격리 env는 영향받지 않는다
        let _g: MutexGuard<'_, ()> = env_lock();
        std::env::set_var("HERDR_READONLY", "1");
        let isolated = HookEnv::isolated();
        assert!(run_guard("bad json", &isolated).is_allow());
        std::env::remove_var("HERDR_READONLY");
    }

    // ---------- collect ----------

    fn collect_env(db_path: &std::path::Path) -> HookEnv {
        let mut e = HookEnv::isolated();
        e.set("HERDR_DB_WRITE", "1")
            .set("DGATE_DB_PATH", db_path.to_str().unwrap());
        e
    }

    fn collect_input(name: &str, args: serde_json::Value) -> String {
        serde_json::json!({
            "toolCall": { "id": "id-1", "name": name, "args": args },
            "stepIdx": 3,
            "conversationId": "conv-1",
            "cwd": "/tmp",
        })
        .to_string()
    }

    #[test]
    fn collect_always_returns_empty_object() {
        let env = collect_env(Path::new("/nonexistent-xyz/db.db"));
        assert_eq!(run_collect("not json", &env), serde_json::json!({}));
        assert_eq!(run_collect("{}", &env), serde_json::json!({}));
        assert_eq!(run_collect("", &env), serde_json::json!({}));
        assert_eq!(
            run_collect(&collect_input("read_file", serde_json::json!({ "path": "a" })), &env),
            serde_json::json!({})
        );
    }

    #[test]
    fn collect_skips_when_db_write_disabled_or_readonly() {
        let tmp = temp_dir("hook-collect-skip");
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("d.db");

        let mut e1 = HookEnv::isolated();
        e1.set("DGATE_DB_PATH", db_path.to_str().unwrap()); // HERDR_DB_WRITE 없음
        run_collect(&collect_input("read_file", serde_json::json!({})), &e1);
        assert!(!db_path.exists(), "DB must not be created without HERDR_DB_WRITE=1");

        let mut e2 = HookEnv::isolated();
        e2.set("HERDR_DB_WRITE", "1")
            .set("DECISION_READONLY", "1")
            .set("DGATE_DB_PATH", db_path.to_str().unwrap());
        run_collect(&collect_input("read_file", serde_json::json!({})), &e2);
        assert!(!db_path.exists(), "DB must not be created in DECISION_READONLY=1");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_records_event_and_hook_coverage() {
        let tmp = temp_dir("hook-collect-write");
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("d.db");
        let env = collect_env(&db_path);

        let out = run_collect(&collect_input("read_file", serde_json::json!({ "path": "a.txt" })), &env);
        assert_eq!(out, serde_json::json!({}));
        assert!(db_path.exists());

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let (source, tool, ok, dedupe): (String, String, i64, String) = conn
            .query_row(
                "SELECT source, tool_name, ok, dedupe_key FROM decision_events",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap();
        assert_eq!(source, "hook");
        assert_eq!(tool, "read_file");
        assert_eq!(ok, 1);
        assert_eq!(dedupe, "hook:conv-1:id-1");
        let coverage: i64 = conn
            .query_row(
                "SELECT has_hook_coverage FROM session_cursor WHERE conversation_id = 'conv-1'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(coverage, 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_dedupes_repeated_tool_call_ids() {
        let tmp = temp_dir("hook-collect-dedupe");
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("d.db");
        let env = collect_env(&db_path);

        let input = collect_input("run_command", serde_json::json!({ "CommandLine": "ls" }));
        run_collect(&input, &env);
        run_collect(&input, &env);

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM decision_events", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1, "dedupe_key must prevent double-write");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_records_failure_with_redacted_snippet() {
        let tmp = temp_dir("hook-collect-fail");
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("d.db");
        let env = collect_env(&db_path);

        let input = serde_json::json!({
            "toolCall": { "id": 7, "name": "run_command", "args": { "command": "curl https://x" } },
            "stepIdx": 1,
            "conversationId": "conv-e",
            "cwd": "/tmp",
            "error": "boom MY_API_KEY=abcdef123456 tail",
        })
        .to_string();
        run_collect(&input, &env);

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let (ok, snippet, dedupe): (i64, Option<String>, String) = conn
            .query_row(
                "SELECT ok, error_snippet, dedupe_key FROM decision_events",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(ok, 0);
        assert_eq!(dedupe, "hook:conv-e:7");
        assert!(snippet.as_deref().unwrap_or("").contains("MY_API_KEY=<redacted>"), "{:?}", snippet);
        assert!(!snippet.unwrap_or_default().contains("abcdef123456"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_skips_self_invocation() {
        let tmp = temp_dir("hook-collect-self");
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("d.db");
        let env = collect_env(&db_path);

        // commandLine 자기 호출
        run_collect(
            &collect_input("run_command", serde_json::json!({ "command": "node src/decision/dg.ts stats" })),
            &env,
        );
        // path 인자 자기 호출 (파일 읽기가 dg-hook.ts)
        run_collect(
            &collect_input("read_file", serde_json::json!({ "path": "hooks/dg-hook.ts" })),
            &env,
        );
        run_collect(
            &collect_input("read_file", serde_json::json!({ "file_path": ".agents/hooks/dg-hook.ts" })),
            &env,
        );
        assert!(!db_path.exists(), "self-invocations must not even open the DB path writes");

        // 비자기 호출은 정상 기록
        run_collect(&collect_input("read_file", serde_json::json!({ "path": "src/a.ts" })), &env);
        assert!(db_path.exists());
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let n: i64 = conn.query_row("SELECT COUNT(*) FROM decision_events", [], |r| r.get(0)).unwrap();
        assert_eq!(n, 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_missing_tool_name_is_noop() {
        let tmp = temp_dir("hook-collect-noname");
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("d.db");
        let env = collect_env(&db_path);
        run_collect(&serde_json::json!({ "toolCall": { "id": 1 } }).to_string(), &env);
        run_collect(&serde_json::json!({}).to_string(), &env);
        assert!(!db_path.exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_error_false_and_object_forms() {
        let tmp = temp_dir("hook-collect-errform");
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("d.db");
        let env = collect_env(&db_path);

        // error: false → ok=1
        let i1 = serde_json::json!({
            "toolCall": { "id": "a", "name": "ls", "args": {} },
            "conversationId": "c1", "cwd": "/tmp", "error": false
        })
        .to_string();
        run_collect(&i1, &env);
        // error: 객체 → ok=0, JSON 문자열 스니펫
        let i2 = serde_json::json!({
            "toolCall": { "id": "b", "name": "ls", "args": {} },
            "conversationId": "c1", "cwd": "/tmp",
            "error": { "code": "EFAIL", "key": "MY_API_KEY=abcdefghijklmnop" }
        })
        .to_string();
        run_collect(&i2, &env);

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let mut stmt = conn
            .prepare("SELECT dedupe_key, ok, error_snippet FROM decision_events ORDER BY event_id")
            .unwrap();
        let rows: Vec<(String, i64, Option<String>)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "hook:c1:a");
        assert_eq!(rows[0].1, 1);
        assert_eq!(rows[0].2, None);
        assert_eq!(rows[1].0, "hook:c1:b");
        assert_eq!(rows[1].1, 0);
        let snip = rows[1].2.clone().unwrap();
        assert!(snip.contains("<redacted>"), "{}", snip);
        assert!(!snip.contains("abcdefghijklmnop"));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_conversation_id_null_uses_ts_null_string() {
        let tmp = temp_dir("hook-collect-nullconv");
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("d.db");
        let env = collect_env(&db_path);
        let input = serde_json::json!({
            "toolCall": { "name": "ls", "args": {} },
            "cwd": "/tmp",
        })
        .to_string();
        run_collect(&input, &env);
        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let dedupe: String = conn
            .query_row("SELECT dedupe_key FROM decision_events", [], |r| r.get(0))
            .unwrap();
        assert_eq!(dedupe, "hook:null:undefined");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn collect_tags_nested_tool_calls_without_violating_cause_check() {
        let tmp = temp_dir("hook-collect-nested");
        std::fs::create_dir_all(&tmp).unwrap();
        let db_path = tmp.join("d.db");
        let env = collect_env(&db_path);

        let nested_parent = serde_json::json!({
            "toolCall": { "id": "p1/1", "name": "read", "args": { "path": "src/lib.rs" } },
            "parentToolCallId": "p1",
            "conversationId": "conv-n",
            "cwd": "/tmp",
        })
        .to_string();
        run_collect(&nested_parent, &env);

        let nested_flag = serde_json::json!({
            "toolCall": { "id": "p1/2", "name": "edit", "args": { "path": "src/lib.rs" } },
            "isNested": true,
            "conversationId": "conv-n",
            "cwd": "/tmp",
        })
        .to_string();
        run_collect(&nested_flag, &env);

        let conn = rusqlite::Connection::open(&db_path).unwrap();
        let mut stmt = conn
            .prepare("SELECT dedupe_key, tool_class, ok FROM decision_events ORDER BY event_id")
            .unwrap();
        let rows: Vec<(String, String, i64)> = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .flatten()
            .collect();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "hook:nested:conv-n:p1/1");
        assert_eq!(rows[0].1, "file_read");
        assert_eq!(rows[0].2, 1);
        assert_eq!(rows[1].0, "hook:nested:conv-n:p1/2");
        assert_eq!(rows[1].1, "file_edit");
        assert_eq!(rows[1].2, 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // ---------- Evidence Counter ----------

    #[test]
    fn outputfile_dot_notation_is_blocked_for_vitest_npx_and_pnpm() {
        for cmd in [
            "vitest run --outputFile.json=x",
            "vitest run --outputFile.junit=out.xml",
            "vitest run --outputFile.html",
            "npx vitest run --outputFile.json=x",
            "pnpm exec vitest run --outputFile.junit=out.xml",
        ] {
            assert_eq!(
                readonly_command_verdict(cmd),
                (false, Some(DENY_NOT_WHITELISTED_REASON)),
                "cmd={cmd}"
            );
        }
        for cmd in [
            "vitest run foo.test.ts",
            "pnpm exec vitest run foo.test.ts",
            "pnpm check:fast --json",
        ] {
            assert_eq!(readonly_command_verdict(cmd), (true, None), "cmd={cmd}");
        }
    }

    #[test]
    fn evidence_log_path_resolution_prefers_override_then_xdg_then_home() {
        let mut env = HookEnv::isolated();
        env.set("HOME", "/home/evidence-home");
        env.set("XDG_STATE_HOME", "/xdg/state");
        env.set("DGATE_EVIDENCE_LOG", "/tmp/custom-evidence.jsonl");
        assert_eq!(
            resolve_evidence_log_path(&env),
            Some(PathBuf::from("/tmp/custom-evidence.jsonl"))
        );

        let mut env = HookEnv::isolated();
        env.set("HOME", "/home/evidence-home");
        env.set("XDG_STATE_HOME", "/xdg/state");
        assert_eq!(
            resolve_evidence_log_path(&env),
            Some(PathBuf::from("/xdg/state/dgate").join(EVIDENCE_LOG_FILE_NAME))
        );

        let mut env = HookEnv::isolated();
        env.set("HOME", "/home/evidence-home");
        assert_eq!(
            resolve_evidence_log_path(&env),
            Some(PathBuf::from("/home/evidence-home/.local/state/dgate").join(EVIDENCE_LOG_FILE_NAME))
        );
        assert_eq!(resolve_evidence_log_path(&HookEnv::isolated()), None);
    }

    #[test]
    fn evidence_counter_append_is_jsonl_and_fail_open() {
        let tmp = temp_dir("evidence-append");
        std::fs::create_dir_all(&tmp).unwrap();
        let log = tmp.join("evidence.jsonl");
        let mut env = HookEnv::isolated();
        env.set("DGATE_EVIDENCE_LOG", &log.display().to_string());
        let record = EvidenceCounterRecord {
            schema_version: EVIDENCE_COUNTER_SCHEMA_VERSION,
            ts_ms: 123,
            project_id: "proj_test".to_string(),
            session_id: "session-test".to_string(),
            rule_id: "rule_test".to_string(),
            outcome: EvidenceCounterOutcome::Applied,
        };
        assert!(record_evidence_counter(&env, &record));
        assert!(record_evidence_counter(&env, &record));
        let raw = std::fs::read_to_string(&log).unwrap();
        assert_eq!(raw.lines().count(), 2);
        let parsed: EvidenceCounterRecord = serde_json::from_str(raw.lines().next().unwrap()).unwrap();
        assert_eq!(parsed, record);

        assert!(!record_evidence_counter(&HookEnv::isolated(), &record), "경로 없음은 조용히 false");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn run_guard_records_matched_and_blocked_without_command_text() {
        let tmp = temp_dir("evidence-guard");
        std::fs::create_dir_all(&tmp).unwrap();
        let log = tmp.join("evidence.jsonl");
        let mut env = ro_env();
        env.set("DGATE_EVIDENCE_LOG", &log.display().to_string());
        env.set("HERDR_FORK_ID", "fk-evidence-test");
        let input = serde_json::json!({
            "toolCall": {"id": "t1", "name": "run_command", "args": {"CommandLine": "vitest run --outputFile.json=secret.xml"}},
            "conversationId": "conv-evidence",
            "cwd": tmp.display().to_string(),
        })
        .to_string();
        let decision = run_guard(&input, &env);
        assert!(!decision.is_allow());
        let raw = std::fs::read_to_string(&log).unwrap();
        assert!(!raw.contains("outputFile"), "원문 명령·인자는 원장에 기록하지 않는다: {raw}");
        let rows: Vec<Value> = raw
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert!(rows.iter().any(|v| v["rule_id"] == "readonly_shell_guard" && v["outcome"] == "matched"), "{rows:?}");
        assert!(rows.iter().any(|v| v["rule_id"] == "readonly_shell_guard" && v["outcome"] == "blocked"), "{rows:?}");
        assert!(rows.iter().all(|v| v["session_id"] == "fk-evidence-test"), "{rows:?}");
        assert!(rows.iter().all(|v| v["project_id"].as_str().unwrap_or("").starts_with("proj_")), "{rows:?}");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn evidence_log_tamper_commands_are_denied_but_reads_are_allowed() {
        let tmp = temp_dir("evidence-tamper");
        std::fs::create_dir_all(&tmp).unwrap();
        let log = tmp.join(EVIDENCE_LOG_FILE_NAME);
        let cmd = format!("echo forged > {}", log.display());
        let denied = resource_guard(&cmd, &tmp, None);
        assert!(denied.as_ref().is_some_and(|d| !d.is_allow()), "{denied:?}");
        let cmd = format!("python3 -c 'open(\"{}\",\"w\").write(\"x\")'", log.display());
        let denied = resource_guard(&cmd, &tmp, None);
        assert!(denied.as_ref().is_some_and(|d| !d.is_allow()), "{denied:?}");
        let cmd = format!("cat {}", log.display());
        assert!(resource_guard(&cmd, &tmp, None).is_none(), "읽기는 변조 쓰기 가드 대상이 아니다");
        let _ = std::fs::remove_dir_all(&tmp);
    }

    // ---------- 모드 dispatch ----------

    #[test]
    fn run_hook_mode_dispatches_and_unknown_mode_is_fail_open() {
        let env = ro_env();
        assert_eq!(run_hook_mode("--guard", "bad", &env), serde_json::json!({ "decision": "deny", "reason": FAIL_CLOSED_REASON }).to_string());
        assert_eq!(run_hook_mode("--collect", "bad", &env), "{}");
        assert_eq!(run_hook_mode("--whatever", "bad", &env), "{}");
        assert_eq!(
            run_hook_mode("--guard", &run_cmd_json("ls"), &env),
            r#"{"decision":"allow"}"#
        );
    }

    #[test]
    fn readonly_verdict_unit_matrix() {
        assert_eq!(readonly_command_verdict("ls"), (true, None));
        assert_eq!(
            readonly_command_verdict("git push"),
            (false, Some(DENY_NOT_WHITELISTED_REASON))
        );
        assert_eq!(
            readonly_command_verdict(""),
            (false, Some(DENY_NOT_WHITELISTED_REASON))
        );
        assert_eq!(
            readonly_command_verdict("   "),
            (false, Some(DENY_NOT_WHITELISTED_REASON))
        );
        assert_eq!(
            readonly_command_verdict("ls\n"),
            (false, Some(DENY_MULTILINE_REASON))
        );
    }

    #[test]
    fn lead_explore_soft_warning_triggers_at_threshold_and_resets_on_delegation() {
        let dir = std::env::temp_dir().join(format!(
            "dg-explore-streak-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);

        let mut env = HookEnv::isolated();
        env.set("HC_TERMINAL_ID", "t-lead-1");
        env.set("DGATE_EXPLORE_STREAK_DIR", &dir.display().to_string());
        env.set("DGATE_EXPLORE_WARN_THRESHOLD", "3");

        let read_src = |p: &str| {
            serde_json::json!({
                "conversationId": "conv-lead-1",
                "toolCall": { "name": "read_file", "args": { "Path": p } }
            })
            .to_string()
        };

        // .herdr 메타 파일 읽기는 카운트하지 않는다.
        let meta = run_guard(&read_src("/repo/.herdr/verify/verdict.json"), &env);
        assert!(meta.is_allow());
        assert!(meta.reason.is_none());

        // 1회·2회: 경고 없이 허용
        assert!(run_guard(&read_src("/repo/src/a.ts"), &env).reason.is_none());
        assert!(run_guard(&read_src("/repo/src/b.ts"), &env).reason.is_none());

        // 3회 도달: 여전히 allow(차단 없음) + PreToolUse 표준 `reason` 필드로 dg explore 권고 주입!
        let d3 = run_guard(&read_src("/repo/src/c.ts"), &env);
        assert!(d3.is_allow());
        let msg = d3.reason.as_deref().expect("soft explore warning expected");
        assert!(msg.contains("dg explore"), "{msg}");
        let j = d3.to_json();
        assert!(j.contains(r#""decision":"allow""#));
        assert!(j.contains(r#""reason":"#));
        assert!(!j.contains("systemMessage"));

        // `dg explore` 호출 시 스트릭 리셋 → 다음 읽기는 다시 1회차(경고 없음)
        let del = run_guard(&run_cmd_json("dg explore \"check modules\""), &env);
        assert!(del.is_allow());
        assert!(del.reason.is_none());
        assert!(run_guard(&read_src("/repo/src/d.ts"), &env).reason.is_none());

        // 비-리드 역할(coder) · readonly · opt-out(DGATE_EXPLORE_WARN=0)에서는 경고 안 뜸
        let mut opt_out = env.clone();
        opt_out.set("DGATE_EXPLORE_WARN", "0");
        for _ in 0..4 {
            assert!(run_guard(&read_src("/repo/src/x.ts"), &opt_out).reason.is_none());
        }
        let mut coder_env = env.clone();
        coder_env.set("HERDR_ROLE", "coder");
        for _ in 0..4 {
            assert!(run_guard(&read_src("/repo/src/y.ts"), &coder_env).reason.is_none());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn collect_auto_registers_non_standard_todo_file_and_respects_opt_out() {
        let dir = temp_dir("collect-todo-autoreg");
        std::fs::create_dir_all(dir.join(".git")).unwrap();
        let todo_path = dir.join("docs").join("plans").join("wave1-todo.md");
        std::fs::create_dir_all(todo_path.parent().unwrap()).unwrap();
        std::fs::write(&todo_path, "- [ ] first task\n- [ ] second task\n").unwrap();

        let payload = serde_json::json!({
            "toolCall": {
                "id": "tc-todo-1",
                "name": "write_file",
                "args": { "Path": todo_path.to_string_lossy() }
            },
            "cwd": dir.to_string_lossy(),
        })
        .to_string();

        // opt-out(DGATE_TODO_AUTO_REGISTER=0)이면 등록하지 않는다.
        let mut opt_out = plain_env();
        opt_out.set("DGATE_TODO_AUTO_REGISTER", "0");
        assert_eq!(run_collect(&payload, &opt_out), serde_json::json!({}));
        assert_eq!(crate::task_progress::read_todo_location_file(&dir), None);

        // readonly면 등록하지 않는다.
        assert_eq!(run_collect(&payload, &ro_env()), serde_json::json!({}));
        assert_eq!(crate::task_progress::read_todo_location_file(&dir), None);

        // 기본(비-readonly)에서는 자동 등록된다(HERDR_DB_WRITE=1 불필요).
        assert_eq!(run_collect(&payload, &plain_env()), serde_json::json!({}));
        assert_eq!(
            crate::task_progress::read_todo_location_file(&dir).as_deref(),
            Some("docs/plans/wave1-todo.md")
        );

        let _ = std::fs::remove_dir_all(&dir);
    }
}
