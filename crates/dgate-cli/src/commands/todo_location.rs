//! `dg todo-location` — 프로젝트 TODO 파일 위치를 dgate에 등록/조회/해제(읽기·쓰기는 `<repo>/.herdr/todo-path` 한 줄).
//!
//! 웹 대시보드(`dg serve`)는 이 규칙이 있는 저장소의 TODO를 왼쪽 할 일 패널에서 바로 보여 준다. 에이전트가 TODO 파일을
//! 새로 만들 때마다 `dg todo-location <위치규칙> --repo <repo>`로 등록하게 하는 것이 이 명령의 목적이다
//! (위치를 사람이 일일이 물어보지 않게). 규칙 형식은 `dgate_core::task_progress::validate_task_location_spec` 참조
//! (예: `doc/plans/*todo.md`, `plans/*todo.md`).
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::args::{optional_flag, ParsedArgs, UsageError};
use crate::util::prelude::*;

const TODO_PATH_FILE: &str = ".herdr/todo-path";

fn resolve_repo(args: &ParsedArgs) -> Result<PathBuf, DgError> {
    let raw = optional_flag(args, "repo")
        .or_else(|| std::env::var("DG_REPO").ok())
        .unwrap_or_else(|| ".".to_string());
    let p = PathBuf::from(raw.trim());
    let canon = p
        .canonicalize()
        .map_err(|e| DgError::Usage(UsageError(format!("--repo \"{raw}\" 경로를 찾을 수 없음: {e}"))))?;
    Ok(canon)
}

fn current_spec(repo: &Path) -> Option<String> {
    let text = std::fs::read_to_string(repo.join(TODO_PATH_FILE)).ok()?;
    let line = text.lines().find(|l| !l.trim().is_empty())?.trim().to_string();
    if line.is_empty() { None } else { Some(line) }
}

/// 위치 규칙 쓰기(원자적: 임시 파일 → rename). 성공 시 (규칙, 찾은 TODO 항목 수)를 돌려준다.
pub fn set_todo_location(repo: &Path, spec: &str) -> Result<(String, Option<usize>), DgError> {
    let spec = spec.trim();
    dgate_core::task_progress::validate_task_location_spec(spec)
        .map_err(|e| DgError::Usage(UsageError(format!("TODO 위치 규칙이 잘못됨: {e} (예: doc/plans/*todo.md)"))))?;
    let dir = repo.join(".herdr");
    std::fs::create_dir_all(&dir).map_err(|e| DgError::Fatal(format!(".herdr 생성 실패: {e}")))?;
    let target = dir.join("todo-path");
    let tmp = dir.join(format!(".todo-path.tmp-{}", std::process::id()));
    std::fs::write(&tmp, format!("{spec}\n")).map_err(|e| DgError::Fatal(format!("todo-path 쓰기 실패: {e}")))?;
    std::fs::rename(&tmp, &target).map_err(|e| DgError::Fatal(format!("todo-path 적용 실패: {e}")))?;
    let found = dgate_core::task_progress::read_task_progress_at(repo, spec)
        .ok()
        .flatten()
        .map(|tp| tp.total);
    Ok((spec.to_string(), found))
}

pub fn cmd_todo_location(args: &ParsedArgs, json: bool) -> CmdResult {
    let repo = resolve_repo(args)?;
    let sub = args.rest.first().map(String::as_str).unwrap_or("show");
    let out = std::io::stdout();
    match sub {
        "show" => {
            let spec = current_spec(&repo);
            let found = spec
                .as_deref()
                .and_then(|s| dgate_core::task_progress::read_task_progress_at(&repo, s).ok().flatten())
                .map(|tp| (tp.done, tp.total, tp.source_name));
            if json {
                println!(
                    "{}",
                    serde_json::json!({
                        "repo": repo,
                        "todo_location": spec,
                        "progress": found.as_ref().map(|(d, t, s)| serde_json::json!({"done": d, "total": t, "source_name": s})),
                    })
                );
            } else {
                match (&spec, found) {
                    (Some(s), Some((done, total, src))) => {
                        let _ = writeln!(out.lock(), "[todo-location] {s}  ({done}/{total} 완료 · {src})  — {}", repo.display());
                    }
                    (Some(s), None) => {
                        let _ = writeln!(out.lock(), "[todo-location] {s}  (아직 매칭되는 TODO 파일 없음)  — {}", repo.display());
                    }
                    (None, _) => {
                        let _ = writeln!(out.lock(), "[todo-location] 미등록 — {}", repo.display());
                        let _ = writeln!(out.lock(), "  등록: dg todo-location <위치규칙> --repo <dir>   (예: doc/plans/*todo.md)");
                    }
                }
            }
            Ok(0)
        }
        "clear" => {
            let target = repo.join(TODO_PATH_FILE);
            match std::fs::remove_file(&target) {
                Ok(()) => {
                    if json {
                        println!("{}", serde_json::json!({"ok": true, "repo": repo, "todo_location": null}));
                    } else {
                        let _ = writeln!(out.lock(), "[todo-location] 해제 — {}", repo.display());
                    }
                    Ok(0)
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    if json {
                        println!("{}", serde_json::json!({"ok": true, "repo": repo, "todo_location": null, "note": "already unset"}));
                    } else {
                        let _ = writeln!(out.lock(), "[todo-location] 이미 미등록 — {}", repo.display());
                    }
                    Ok(0)
                }
                Err(e) => Err(DgError::Fatal(format!("todo-path 삭제 실패: {e}"))),
            }
        }
        spec => {
            let (saved, found) = set_todo_location(&repo, spec)?;
            if json {
                println!(
                    "{}",
                    serde_json::json!({"ok": true, "repo": repo, "todo_location": saved, "total": found})
                );
            } else {
                match found {
                    Some(total) => {
                        let _ = writeln!(out.lock(), "[todo-location] 등록 {saved}  (TODO 항목 {total}개 확인)  — {}", repo.display());
                    }
                    None => {
                        let _ = writeln!(out.lock(), "[todo-location] 등록 {saved}  (⚠ 아직 매칭되는 TODO 파일 없음 — 파일을 그 위치에 만들 것)  — {}", repo.display());
                    }
                }
                let _ = writeln!(out.lock(), "  웹 대시보드(dg serve) 할 일 패널이 이 위치를 바로 읽는다.");
            }
            Ok(0)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_repo(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("dg-todo-loc-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("doc/plans")).unwrap();
        std::fs::write(
            dir.join("doc/plans/2026-12-01-x-todo.md"),
            "# 할 일\n- [x] P0-1 a\n- [ ] P0-2 b\n",
        )
        .unwrap();
        dir
    }

    #[test]
    fn set_then_read_and_clear() {
        let repo = temp_repo("set");
        assert!(current_spec(&repo).is_none());
        let (saved, found) = set_todo_location(&repo, " doc/plans/*todo.md ").unwrap();
        assert_eq!(saved, "doc/plans/*todo.md");
        assert_eq!(found, Some(2));
        assert_eq!(current_spec(&repo).as_deref(), Some("doc/plans/*todo.md"));
        std::fs::remove_file(repo.join(TODO_PATH_FILE)).unwrap();
        assert!(current_spec(&repo).is_none());
        let _ = std::fs::remove_dir_all(&repo);
    }

    #[test]
    fn rejects_invalid_spec_without_writing() {
        let repo = temp_repo("bad");
        assert!(set_todo_location(&repo, "").is_err());
        assert!(set_todo_location(&repo, "../escape/*todo.md").is_err());
        assert!(!repo.join(TODO_PATH_FILE).exists());
        let _ = std::fs::remove_dir_all(&repo);
    }
}
