//! `dg explore` — 리드가 직접 다중 파일 읽기·로그/CI 조사를 하지 않고
//! 로스터의 저비용·읽기전용 `explore` 워커를 1줄로 위임 호출하는 CLI.
//!
//! 사용 예:
//!   dg explore "broker.remote-hub.ts 승인 카드 구조 조사"
//!   dg explore --bg --label ci-log "실패한 ci-full 로그 원인 요약"
//!   dg explore --repo /path/to/repo --out /tmp/ctx.md "변경 영향 파일 맵"
//!   dg explore --dry-run --json "리허설"
//!
//! 동작:
//! - 전역/저장소 `roster.json`의 `explore` 슬롯(기본 저비용 readonly 모델)을 자동 해석.
//! - 항상 `HERDR_READONLY=1` · `HERDR_ROLE=explore` + `dg wrap --role explore --route file_select --tool-class file_read`로 감싸
//!   쓰기/수정 차단·스톨 감시·텔레메트리·웹 대시보드 실시간 표시를 일괄 보장.
//! - `--bg` 지정 시 `hc run --bg`로 부모 리드에 자동 연결된 병렬 백그라운드 워커로 기동.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::Instant;

use serde_json::{json, Map};

use crate::args::{bool_flag, optional_flag, ParsedArgs, UsageError};
use crate::util::eprint_line;
use crate::util::prelude::*;
use dgate_core::db::{open_db_safe, resolve_project_identity, OpenDbOptions};
use dgate_core::engine::{self, DecisionBasis, IssueForkInput, RouteId, TTL_EXPLORE_MS};
use dgate_core::roster::{
    self, build_worker_command, resolve_worker_bin, BuildWorkerCommandOptions, RoleSlot,
    RoleWorkerSpec, WorkerCliKind,
};

const DEFAULT_EXPLORE_STALL_MS: u64 = 180_000;
const DEFAULT_EXPLORE_MAX_MS: u64 = 600_000;

/// 위치 인자(프롬프트)와 `--플래그`를 자유로운 순서로 섞어 써도 파싱되게 정규화한다.
pub fn normalize_explore_argv(raw: &[String]) -> Vec<String> {
    let mut flags: Vec<String> = Vec::new();
    let mut positional: Vec<String> = Vec::new();
    let mut passthrough: Vec<String> = Vec::new();
    let mut has_prompt_flag = false;

    let mut i = 0;
    while i < raw.len() {
        let tok = &raw[i];
        if tok == "--" {
            passthrough.extend_from_slice(&raw[i..]);
            break;
        }
        if let Some(key) = tok.strip_prefix("--") {
            if let Some((k, _)) = key.split_once('=') {
                if k == "prompt" {
                    has_prompt_flag = true;
                }
                flags.push(tok.clone());
                i += 1;
            } else if crate::args::BOOL_FLAGS.contains(&key) {
                flags.push(tok.clone());
                i += 1;
            } else {
                if key == "prompt" {
                    has_prompt_flag = true;
                }
                flags.push(tok.clone());
                if i + 1 < raw.len() {
                    flags.push(raw[i + 1].clone());
                    i += 2;
                } else {
                    i += 1;
                }
            }
        } else {
            positional.push(tok.clone());
            i += 1;
        }
    }

    if !positional.is_empty() && !has_prompt_flag {
        flags.push("--prompt".to_string());
        flags.push(positional.join(" "));
    }
    flags.extend(passthrough);
    flags
}

/// `hc run --name` 규격(1~32자 `[a-z0-9-_]`)에 맞는 `explore-<slug>` 라벨을 생성한다.
pub fn build_explore_label(explicit: Option<&str>, prompt: &str) -> String {
    let raw = explicit
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(prompt);
    let stripped = raw
        .strip_prefix("explore-")
        .or_else(|| raw.strip_prefix("explore_"))
        .unwrap_or(raw);
    let mut slug = String::new();
    let mut last_dash = false;
    for ch in stripped.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_alphanumeric() {
            slug.push(lower);
            last_dash = false;
        } else if (lower == '-' || lower == '_' || lower.is_whitespace() || lower == '/' || lower == '.')
            && !slug.is_empty()
            && !last_dash
        {
            slug.push('-');
            last_dash = true;
        }
        if slug.len() >= 22 {
            break;
        }
    }
    let slug = slug.trim_matches('-').to_string();
    if slug.is_empty() {
        let suffix = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() % 100_000)
            .unwrap_or(0);
        format!("explore-{suffix:05}")
    } else {
        format!("explore-{slug}")
    }
}

/// 읽기전용 탐색 지시문을 감싼다 — 워커가 파일을 건드리지 않고 핵심 근거만 간결히 돌려주게 강제.
pub fn build_explore_prompt(user_prompt: &str, bg: bool) -> String {
    let mut out = format!(
        "[READ-ONLY EXPLORE] 저장소 파일을 절대 수정·생성·커밋하지 말고 읽기·검색·조회만 수행하세요.\n\
         조사 결과를 핵심 파일 경로·줄 번호·구조·원인·권장 조치 중심의 간결한 불릿으로 정리해 보고하세요.\n\n\
         조사 요청:\n{}",
        user_prompt.trim()
    );
    if bg {
        out.push_str(
            "\n\n(백그라운드 탐색 완료 후 핵심 요약만 마지막 출력으로 남기고 즉시 종료하세요.)",
        );
    }
    out
}

/// 역할 스펙에 대해 비대화식(headless)·읽기전용 탐색 CLI argv를 조립한다.
pub fn build_explore_worker_argv(spec: &RoleWorkerSpec, full_prompt: &str) -> Vec<String> {
    let mut ro_spec = spec.clone();
    ro_spec.readonly = Some(true);
    let extras: Vec<String> = ro_spec.extra_args.clone().unwrap_or_default();

    match ro_spec.cli {
        WorkerCliKind::Devin => {
            let mut argv = vec![resolve_worker_bin(
                WorkerCliKind::Devin,
                ro_spec.bin.as_deref(),
            )];
            if let Some(m) = ro_spec.model.as_deref().filter(|s| !s.trim().is_empty()) {
                argv.push("--model".to_string());
                argv.push(m.trim().to_string());
            }
            argv.push("--permission-mode".to_string());
            argv.push("auto".to_string());
            argv.push("--respect-workspace-trust".to_string());
            argv.push("false".to_string());
            argv.extend(extras);
            argv.push("-p".to_string());
            argv.push(full_prompt.to_string());
            argv
        }
        WorkerCliKind::Pi => {
            let mut argv = vec![resolve_worker_bin(WorkerCliKind::Pi, ro_spec.bin.as_deref())];
            if let Some(p) = ro_spec.provider.as_deref().filter(|s| !s.trim().is_empty()) {
                argv.push("--provider".to_string());
                argv.push(p.trim().to_string());
            }
            if let Some(m) = ro_spec.model.as_deref().filter(|s| !s.trim().is_empty()) {
                argv.push("--model".to_string());
                argv.push(m.trim().to_string());
            }
            if let Some(t) = ro_spec.thinking.as_deref().filter(|s| !s.trim().is_empty()) {
                argv.push("--thinking".to_string());
                argv.push(t.trim().to_string());
            }
            if !extras.iter().any(|a| a == "--tools") {
                argv.push("--tools".to_string());
                argv.push("read,grep,find,ls".to_string());
            }
            argv.extend(extras);
            argv.push("--no-session".to_string());
            argv.push("--no-extensions".to_string());
            argv.push("--no-mcp".to_string());
            argv.push("--no-approve".to_string());
            argv.push("-p".to_string());
            argv.push(full_prompt.to_string());
            argv
        }
        _ => build_worker_command(
            &ro_spec,
            &BuildWorkerCommandOptions {
                prompt: full_prompt,
                role_brief_path: None,
                interactive: false,
            },
        ),
    }
}

fn resolve_explore_spec(
    repo_dir: &Path,
    roster_path: Option<&str>,
    profile_opt: Option<&str>,
    cli_override: Option<&str>,
    model_override: Option<&str>,
) -> Result<(String, RoleWorkerSpec), DgError> {
    let loaded = roster::load_roster_config_quiet(roster_path, Some(repo_dir));
    let requested = profile_opt.unwrap_or(loaded.config.default_profile.as_str());
    let (profile_name, profile, _fb) = roster::resolve_roster_profile(&loaded.config, requested);
    let mut spec = profile
        .roles
        .get(&RoleSlot::Explore)
        .cloned()
        .unwrap_or_else(|| {
            RoleWorkerSpec::new(
                WorkerCliKind::Pi,
                None,
                None,
                Some("low"),
                None,
                true,
                false,
                None,
                1.0,
            )
        });
    if let Some(raw_cli) = cli_override.map(str::trim).filter(|s| !s.is_empty()) {
        spec.cli = match raw_cli.to_ascii_lowercase().as_str() {
            "pi" => WorkerCliKind::Pi,
            "devin" => WorkerCliKind::Devin,
            "agy" => WorkerCliKind::Agy,
            "claude" => WorkerCliKind::Claude,
            "codex" => WorkerCliKind::Codex,
            other => {
                return Err(DgError::Usage(UsageError(format!(
                    "unknown --cli \"{other}\" (expected pi|devin|agy|claude|codex)"
                ))));
            }
        };
        spec.bin = None;
    }
    if let Some(m) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
        spec.model = Some(m.to_string());
    }
    spec.readonly = Some(true);
    Ok((profile_name, spec))
}

fn resolve_dg_bin() -> String {
    std::env::current_exe()
        .ok()
        .filter(|p| p.exists())
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "dg".to_string())
}

fn resolve_pi_verify_dir() -> Option<PathBuf> {
    let home = std::env::var_os("HOME")?;
    let p = PathBuf::from(home).join(".pi").join("agent-verify");
    p.is_dir().then_some(p)
}

fn issue_explore_fork(
    db_path: Option<&str>,
    repo_dir: &Path,
    label: &str,
    prompt: &str,
    dry_run: bool,
) -> Option<String> {
    if dry_run {
        return Some("fk_dry_explore".to_string());
    }
    let conn = open_db_safe(
        db_path,
        OpenDbOptions {
            read_only: false,
            busy_timeout_ms: Some(3000),
        },
    )?;
    let identity = resolve_project_identity(repo_dir);
    let mut meta = Map::new();
    meta.insert("role".to_string(), json!("explore"));
    meta.insert("label".to_string(), json!(label));
    meta.insert("via".to_string(), json!("dg_explore"));
    let title: String = prompt.trim().chars().take(120).collect();
    let conv = std::env::var("HERDR_CONVERSATION")
        .ok()
        .filter(|s| !s.trim().is_empty());
    engine::issue_fork(
        &conn,
        &IssueForkInput {
            project_id: &identity.project_id,
            project_label: &identity.project_label,
            route: RouteId::FileSelect,
            tool_class: "file_read",
            decision: "sharp",
            p_at_gate: 0.85,
            basis_at_gate: DecisionBasis::Prior,
            forced_split: false,
            conversation_id: conv.as_deref(),
            ttl_ms: Some(TTL_EXPLORE_MS),
            title: if title.is_empty() { None } else { Some(&title) },
            metadata: Some(&meta),
            now_ms: None,
        },
    )
    .ok()
}

fn build_wrap_argv(
    dg_bin: &str,
    repo_dir: &Path,
    label: &str,
    fork_id: Option<&str>,
    stall_ms: u64,
    max_ms: u64,
    worker_argv: &[String],
) -> Vec<String> {
    let mut argv = vec![
        dg_bin.to_string(),
        "wrap".to_string(),
        "--route".to_string(),
        "file_select".to_string(),
        "--tool-class".to_string(),
        "file_read".to_string(),
        "--role".to_string(),
        "explore".to_string(),
        "--label".to_string(),
        label.to_string(),
        "--project".to_string(),
        repo_dir.display().to_string(),
        "--stall-ms".to_string(),
        stall_ms.to_string(),
        "--max-ms".to_string(),
        max_ms.to_string(),
        "--require-stdout-nonempty".to_string(),
    ];
    if let Some(fk) = fork_id {
        argv.push("--fork".to_string());
        argv.push(fk.to_string());
    }
    argv.push("--".to_string());
    argv.extend(worker_argv.iter().cloned());
    argv
}

fn build_hc_bg_argv(
    hc_bin: &str,
    label: &str,
    repo_dir: &Path,
    fork_id: Option<&str>,
    pi_agent_dir: Option<&Path>,
    wrap_argv: &[String],
) -> Vec<String> {
    let mut argv = vec![
        hc_bin.to_string(),
        "run".to_string(),
        "--bg".to_string(),
        "--name".to_string(),
        label.to_string(),
        "--cwd".to_string(),
        repo_dir.display().to_string(),
    ];
    if let Some(fk) = fork_id {
        argv.push("--label".to_string());
        argv.push(format!("dg.fork={fk}"));
    }
    argv.push("--".to_string());
    argv.push("env".to_string());
    argv.push("HERDR_READONLY=1".to_string());
    argv.push("HERDR_ROLE=explore".to_string());
    if let Some(dir) = pi_agent_dir {
        argv.push(format!("PI_CODING_AGENT_DIR={}", dir.display()));
    }
    argv.extend(wrap_argv.iter().cloned());
    argv
}

pub fn cmd_explore(args: &ParsedArgs, json_out: bool) -> CmdResult {
    let prompt_owned = optional_flag(args, "prompt")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .ok_or_else(|| {
            DgError::Usage(UsageError(
                "missing exploration prompt — usage: dg explore \"<조사 범위>\" [--repo <dir>] [--label <slug>] [--bg] [--out <file>] [--dry-run] [--json]"
                    .to_string(),
            ))
        })?;
    let prompt = prompt_owned.as_str();

    let repo_dir: PathBuf = match optional_flag(args, "repo")
        .or_else(|| optional_flag(args, "project"))
    {
        Some(p) => PathBuf::from(p),
        None => std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")),
    };
    let repo_dir = std::fs::canonicalize(&repo_dir).unwrap_or(repo_dir);
    let roster_path = optional_flag(args, "roster");
    let profile_opt = optional_flag(args, "profile");
    let cli_override = optional_flag(args, "cli");
    let model_override = optional_flag(args, "model");
    let bg = bool_flag(args, "bg");
    let dry_run = bool_flag(args, "dry-run");
    let out_path = optional_flag(args, "out").map(PathBuf::from);
    let db_path = optional_flag(args, "db");
    let label_flag = optional_flag(args, "label");

    let stall_ms: u64 = match optional_flag(args, "stall-ms") {
        None => DEFAULT_EXPLORE_STALL_MS,
        Some(raw) => raw.trim().parse::<u64>().map_err(|_| {
            DgError::Usage(UsageError(format!(
                "invalid --stall-ms \"{raw}\" (expected integer ms)"
            )))
        })?,
    }
    .clamp(10_000, 1_800_000);
    let max_ms: u64 = match optional_flag(args, "max-ms").or_else(|| optional_flag(args, "timeout-ms")) {
        None => DEFAULT_EXPLORE_MAX_MS,
        Some(raw) => raw.trim().parse::<u64>().map_err(|_| {
            DgError::Usage(UsageError(format!(
                "invalid --max-ms \"{raw}\" (expected integer ms)"
            )))
        })?,
    }
    .clamp(15_000, 3_600_000);

    let (profile_name, spec) = resolve_explore_spec(
        &repo_dir,
        roster_path.as_deref(),
        profile_opt.as_deref(),
        cli_override.as_deref(),
        model_override.as_deref(),
    )?;
    let label = build_explore_label(label_flag.as_deref(), prompt);
    let full_prompt = build_explore_prompt(prompt, bg);
    let worker_argv = build_explore_worker_argv(&spec, &full_prompt);
    let fork_id = issue_explore_fork(db_path.as_deref(), &repo_dir, &label, prompt, dry_run);
    let dg_bin = resolve_dg_bin();
    let wrap_argv = build_wrap_argv(
        &dg_bin,
        &repo_dir,
        &label,
        fork_id.as_deref(),
        stall_ms,
        max_ms,
        &worker_argv,
    );
    let pi_dir = if spec.cli == WorkerCliKind::Pi {
        resolve_pi_verify_dir()
    } else {
        None
    };
    let hc_bin = optional_flag(args, "hc-bin").unwrap_or_else(|| "hc".to_string());
    let final_argv = if bg {
        build_hc_bg_argv(
            &hc_bin,
            &label,
            &repo_dir,
            fork_id.as_deref(),
            pi_dir.as_deref(),
            &wrap_argv,
        )
    } else {
        wrap_argv.clone()
    };

    if dry_run {
        let payload = json!({
            "ok": true,
            "dry_run": true,
            "mode": if bg { "bg" } else { "fg" },
            "profile": profile_name,
            "label": label,
            "cli": spec.cli.as_str(),
            "model": spec.model,
            "readonly": true,
            "repo": repo_dir.display().to_string(),
            "fork_id": fork_id,
            "out": out_path.as_ref().map(|p| p.display().to_string()),
            "argv": final_argv,
        });
        if json_out {
            println!("{}", payload);
        } else {
            println!(
                "[dg explore dry-run] mode={} label={} cli={} model={} fork={}",
                if bg { "bg" } else { "fg" },
                label,
                spec.cli.as_str(),
                spec.model.as_deref().unwrap_or("(default)"),
                fork_id.as_deref().unwrap_or("-")
            );
            println!("argv: {}", final_argv.join(" "));
        }
        return Ok(0);
    }

    let started = Instant::now();
    if bg {
        let out = Command::new(&final_argv[0])
            .args(&final_argv[1..])
            .current_dir(&repo_dir)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| DgError::Fatal(format!("hc run --bg 실행 실패: {e}")))?;
        let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        let ok = out.status.success();
        let code = out.status.code().unwrap_or(if ok { 0 } else { 1 });
        if json_out {
            println!(
                "{}",
                json!({
                    "ok": ok,
                    "mode": "bg",
                    "label": label,
                    "cli": spec.cli.as_str(),
                    "model": spec.model,
                    "fork_id": fork_id,
                    "stdout": stdout,
                    "stderr": stderr,
                    "exit_code": code,
                })
            );
        } else {
            if !stdout.is_empty() {
                println!("{stdout}");
            }
            if !stderr.is_empty() {
                eprint_line(&stderr);
            }
        }
        return Ok(code);
    }

    // Foreground 동기 실행 — HERDR_READONLY=1 강제, stdout 캡처 후 출력(+선택 --out 저장)
    let mut cmd = Command::new(&final_argv[0]);
    cmd.args(&final_argv[1..])
        .current_dir(&repo_dir)
        .env("HERDR_READONLY", "1")
        .env("HERDR_ROLE", "explore")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(dir) = &pi_dir {
        cmd.env("PI_CODING_AGENT_DIR", dir);
    }
    let out = cmd
        .output()
        .map_err(|e| DgError::Fatal(format!("dg explore 실행 실패: {e}")))?;
    let duration_ms = started.elapsed().as_millis() as u64;
    let stdout = String::from_utf8_lossy(&out.stdout).to_string();
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    let ok = out.status.success();
    let code = out.status.code().unwrap_or(if ok { 0 } else { 1 });

    if let Some(ref p) = out_path {
        if let Some(parent) = p.parent().filter(|d| !d.as_os_str().is_empty()) {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::write(p, &stdout) {
            eprint_line(&format!("[dg explore] --out 저장 실패 ({}): {e}", p.display()));
        }
    }

    if json_out {
        println!(
            "{}",
            json!({
                "ok": ok,
                "mode": "fg",
                "label": label,
                "cli": spec.cli.as_str(),
                "model": spec.model,
                "fork_id": fork_id,
                "duration_ms": duration_ms,
                "out": out_path.as_ref().map(|p| p.display().to_string()),
                "output": stdout.trim(),
                "stderr": stderr.trim(),
                "exit_code": code,
            })
        );
    } else {
        if !stdout.is_empty() {
            print!("{stdout}");
        }
        if !stderr.is_empty() {
            eprint!("{stderr}");
        }
    }
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::parse_args;

    #[test]
    fn normalize_explore_argv_extracts_positional_prompt_alongside_flags() {
        let raw: Vec<String> = [
            "--bg",
            "--label",
            "ci-fail",
            "조사할",
            "내용",
            "--dry-run",
            "--json",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let norm = normalize_explore_argv(&raw);
        let parsed = parse_args(&norm).expect("valid args");
        assert!(bool_flag(&parsed, "bg"));
        assert!(bool_flag(&parsed, "dry-run"));
        assert!(bool_flag(&parsed, "json"));
        assert_eq!(optional_flag(&parsed, "label").as_deref(), Some("ci-fail"));
        assert_eq!(optional_flag(&parsed, "prompt").as_deref(), Some("조사할 내용"));
    }

    #[test]
    fn build_explore_label_sanitizes_and_avoids_duplicate_prefix() {
        assert_eq!(build_explore_label(Some("ci-log"), "x"), "explore-ci-log");
        assert_eq!(
            build_explore_label(Some("explore-auth_flow"), "x"),
            "explore-auth-flow"
        );
        assert_eq!(
            build_explore_label(None, "Check broker/remote-hub.ts approval flow"),
            "explore-check-broker-remote-hu"
        );
        // 한글만 있어도 hc name 규칙(ASCII)을 만족하는 fallback 생성
        let ko = build_explore_label(None, "승인 카드 구조 조사");
        assert!(ko.starts_with("explore-"));
        assert!(ko.chars().all(|c| c.is_ascii_alphanumeric() || c == '-'));
        assert!(ko.len() <= 32);
    }

    #[test]
    fn build_explore_worker_argv_enforces_headless_readonly_for_devin_and_pi() {
        let mut devin = RoleWorkerSpec {
            cli: WorkerCliKind::Devin,
            bin: Some("/usr/local/bin/devin".to_string()),
            model: Some("model-low".to_string()),
            readonly: Some(false), // 강제로 true로 덮어써야 함
            ..Default::default()
        };
        let d_argv = build_explore_worker_argv(&devin, "scan repo");
        assert_eq!(
            d_argv,
            vec![
                "/usr/local/bin/devin",
                "--model",
                "model-low",
                "--permission-mode",
                "auto",
                "--respect-workspace-trust",
                "false",
                "-p",
                "scan repo"
            ]
        );

        devin.cli = WorkerCliKind::Pi;
        devin.bin = Some("/usr/local/bin/pi".to_string());
        devin.thinking = Some("low".to_string());
        let p_argv = build_explore_worker_argv(&devin, "scan repo");
        assert!(p_argv.contains(&"--tools".to_string()));
        assert!(p_argv.contains(&"read,grep,find,ls".to_string()));
        assert!(p_argv.contains(&"--no-session".to_string()));
        assert_eq!(p_argv[p_argv.len() - 2], "-p");
        assert_eq!(p_argv[p_argv.len() - 1], "scan repo");
    }

    #[test]
    fn build_hc_bg_argv_sets_readonly_env_and_fork_label() {
        let wrap = vec!["dg".to_string(), "wrap".to_string(), "--".to_string(), "pi".to_string()];
        let argv = build_hc_bg_argv(
            "hc",
            "explore-auth",
            Path::new("/tmp/repo"),
            Some("fk_abc"),
            None,
            &wrap,
        );
        assert_eq!(argv[0], "hc");
        assert_eq!(argv[1], "run");
        assert!(argv.contains(&"--bg".to_string()));
        assert!(argv.contains(&"dg.fork=fk_abc".to_string()));
        assert!(argv.contains(&"HERDR_READONLY=1".to_string()));
        assert!(argv.contains(&"HERDR_ROLE=explore".to_string()));
    }

    #[test]
    fn cmd_explore_dry_run_succeeds_for_fg_and_bg() {
        let raw_fg: Vec<String> = [
            "inspect",
            "files",
            "--cli",
            "devin",
            "--model",
            "fast-low",
            "--dry-run",
            "--json",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed = parse_args(&normalize_explore_argv(&raw_fg)).unwrap();
        assert_eq!(cmd_explore(&parsed, true).unwrap(), 0);

        let raw_bg: Vec<String> = [
            "inspect",
            "files",
            "--bg",
            "--cli",
            "pi",
            "--dry-run",
            "--json",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let parsed_bg = parse_args(&normalize_explore_argv(&raw_bg)).unwrap();
        assert_eq!(cmd_explore(&parsed_bg, true).unwrap(), 0);
    }
}
