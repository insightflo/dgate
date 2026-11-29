//! 마크다운 체크박스 태스크 진행률 — 읽기전용 파서.
//!
//! 목적: 대시보드 Lead 카드에 보여줄 실제 진행률을 레포의 마크다운
//! (`TODO.md` 등)에서 계산한다. 완전 읽기전용이며 파일을 만들거나 쓰지
//! 않는다. 64KiB 읽기 상한 + 최대 32개 파일 스캔 상한으로 비용을 막는다.
//!
//! 외부 연결: `dgate-gui` `poll_once`가 매 폴링 틱마다 호출(UI 스레드 아님).
//!
//! 주의: 코드 펜스(``` · ~~~) 안의 체크박스는 절대 세지 않는다 — 코드
//! 예시가 진행률을 오염시키는 것을 막는다.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// 대시보드에 목록으로 보여주는 체크박스 항목 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskItem {
    /// `]` 뒤 본문(앞뒤 공백 제거, 최대 [`MAX_ITEM_TEXT_CHARS`]).
    pub text: String,
    pub done: bool,
}

/// 단일 레포의 태스크 진행률 — 어느 파일에서 왔는지까지 보존.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskProgress {
    pub source_name: String,
    pub done: usize,
    pub total: usize,
    pub pct: u8,
    /// 파일에 나온 순서대로의 항목. 개수는 `total`까지 세지만 목록은
    /// [`MAX_ITEMS`]까지만 담아 대시보드 페이로드를 막는다.
    pub items: Vec<TaskItem>,
}

/// 읽기전용 파일 읽기 상한(바이트) — 대용량 마크다운의 전부를 읽지 않는다.
const MAX_READ_BYTES: usize = 64 * 1024;
/// 하위 디렉터리 1개당 스캔 최대 파일 수.
const MAX_FILES_PER_DIR: usize = 32;
/// 목록으로 보존할 최대 항목 수.
const MAX_ITEMS: usize = 500;
/// 항목 본문 최대 글자 수.
const MAX_ITEM_TEXT_CHARS: usize = 160;

/// 체크박스 줄 하나를 (완료 여부, `]` 뒤 본문)으로 파싱. 체크박스 줄이 아니면 None.
///
/// 체크박스 줄 = 선택적 들여쓰기 + (`-`|`*`|`+`) + 공백 + `[` + (`x`|`X`|` `) + `]`.
fn parse_checkbox_line(line: &str) -> Option<(bool, &str)> {
    let t = line.trim_start();
    let rest = t
        .strip_prefix('-')
        .or_else(|| t.strip_prefix('*'))
        .or_else(|| t.strip_prefix('+'))
        // 불릿 뒤에는 공백이 최소 1개 필요하다("-[x]"는 체크박스가 아니다).
        .filter(|r| r.starts_with(' ') || r.starts_with('\t'))
        .map(str::trim_start)?;
    let after_bracket = rest.strip_prefix('[')?;
    let mark = after_bracket.chars().next()?;
    if !matches!(mark, 'x' | 'X' | ' ') {
        return None;
    }
    let body = after_bracket[mark.len_utf8()..].strip_prefix(']')?;
    Some((mark != ' ', body))
}

/// 항목 본문 정규화 — 앞뒤 공백 제거 후 글자 단위로 자른다(바이트 중간 절단 방지).
fn item_text(body: &str) -> String {
    let trimmed = body.trim();
    match trimmed.char_indices().nth(MAX_ITEM_TEXT_CHARS) {
        Some((idx, _)) => trimmed[..idx].to_string(),
        None => trimmed.to_string(),
    }
}

/// 펜스 바깥의 체크박스 줄을 모두 모은다. 삼중 백틱/틸드 펜스 내부 줄은
/// 무시한다(펜스 마커 자체도 무시).
fn scan_checklist(content: &str) -> Vec<TaskItem> {
    let mut items = Vec::new();
    let mut fence: Option<&str> = None;
    for line in content.lines() {
        let t = line.trim_start();
        if let Some(f) = fence {
            // 펜스 안: 닫는 마커(동일 문자 3개 시작)만 펜스를 끝낸다.
            if t.starts_with(f) {
                fence = None;
            }
            continue;
        }
        if t.starts_with("```") {
            fence = Some("```");
            continue;
        }
        if t.starts_with("~~~") {
            fence = Some("~~~");
            continue;
        }
        if let Some((done, body)) = parse_checkbox_line(line) {
            items.push(TaskItem {
                text: item_text(body),
                done,
            });
        }
    }
    items
}

/// 마크다운 체크박스 줄을 세서 (done, total)을 반환.
///
/// 체크박스 줄 = 선택적 들여쓰기 + (`-`|`*`|`+`) + 공백 + `[` + (`x`|`X`|` `) + `]`.
/// 삼중 백틱/틸드 펜스 내부 줄은 무시한다(펜스 마커 자체도 무시).
pub fn parse_markdown_checkboxes(content: &str) -> (usize, usize) {
    let items = scan_checklist(content);
    let done = items.iter().filter(|item| item.done).count();
    (done, items.len())
}

/// 루트 후보 파일 — 이 순서(우선순위)대로 확인한다.
const ROOT_CANDIDATES: [&str; 6] = [
    "TODO.md",
    "todo.md",
    "TASKS.md",
    "PLAN.md",
    "plan.md",
    ".herdr/plan.md",
];
/// 하위 디렉터리 후보 — 각각 안의 `.md` 파일을 mtime 내림차순으로 확인.
const SUBDIR_CANDIDATES: [&str; 2] = [".todo-flow", "todo"];

/// `path` 파일을 읽기전용으로 열어 최대 64KiB까지만 읽고 진행률을 계산.
/// 체크박스가 하나도 없으면(total == 0) None.
fn progress_from_file(path: &Path, source_name: &str) -> Option<TaskProgress> {
    let mut file = fs::File::open(path).ok()?;
    let mut buf = vec![0u8; MAX_READ_BYTES];
    let mut n = 0usize;
    loop {
        let read = file.read(&mut buf[n..]).ok()?;
        if read == 0 {
            break;
        }
        n += read;
        if n == MAX_READ_BYTES {
            break;
        }
    }
    buf.truncate(n);
    let content = String::from_utf8_lossy(&buf);
    let mut items = scan_checklist(&content);
    let total = items.len();
    if total == 0 {
        return None;
    }
    let done = items.iter().filter(|item| item.done).count();
    let pct = ((done * 100) / total).min(100) as u8;
    items.truncate(MAX_ITEMS);
    Some(TaskProgress {
        source_name: source_name.to_string(),
        done,
        total,
        pct,
        items,
    })
}

/// 하위 디렉터리의 `.md` 파일들을 mtime 내림차순(최신 먼저)으로 정렬.
/// 읽을 수 없는 항목은 조용히 건너뛴다(결코 죽지 않는다).
fn newest_md_files(dir: &Path) -> Vec<(SystemTime, PathBuf)> {
    let mut out = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(e) => e,
        Err(_) => return out,
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let meta = match fs::metadata(&path) {
            Ok(m) => m,
            Err(_) => continue,
        };
        if !meta.is_file() || path.extension().and_then(|e| e.to_str()) != Some("md") {
            continue;
        }
        if let Ok(mtime) = meta.modified() {
            out.push((mtime, path));
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    out.truncate(MAX_FILES_PER_DIR);
    out
}

/// 레포 디렉터리에서 태스크 진행률을 찾는다 — 엄격 읽기전용.
///
/// 우선순위: ① 루트 `TODO.md`→`todo.md`→`TASKS.md`→`PLAN.md`→`plan.md`→
/// `.herdr/plan.md` ② `todo/`·`.todo-flow/` 안의 최신 mtime `.md`.
/// 체크박스가 있는(total > 0) 첫 파일을 반환하고, 없으면 `None`.
/// 어떤 파일도 만들거나 쓰지 않는다.
pub fn read_repo_task_progress(repo_dir: &Path) -> Option<TaskProgress> {
    // 1) 루트 파일 — 고정 우선순위 순서.
    for rel in ROOT_CANDIDATES {
        let path = repo_dir.join(rel);
        if !path.is_file() {
            continue;
        }
        if let Some(p) = progress_from_file(&path, rel) {
            return Some(p);
        }
    }
    // 2) 하위 디렉터리 — 최신 mtime .md 먼저.
    for dir_rel in SUBDIR_CANDIDATES {
        let dir = repo_dir.join(dir_rel);
        if !dir.is_dir() {
            continue;
        }
        for (_, path) in newest_md_files(&dir) {
            let name = path.file_name()?.to_string_lossy().into_owned();
            let source_name = format!("{}/{}", dir_rel, name);
            if let Some(p) = progress_from_file(&path, &source_name) {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    /// 프로세스별 고유 임시 디렉터리 — 테스트 끝나면 정리.
    struct TempRepo(PathBuf);
    impl TempRepo {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!(
                "dgate-tp-{}-{}-{}",
                tag,
                std::process::id(),
                SystemTime::now()
                    .duration_since(SystemTime::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ));
            fs::create_dir_all(&dir).unwrap();
            TempRepo(dir)
        }
        fn write(&self, rel: &str, content: &str) -> PathBuf {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, content).unwrap();
            p
        }
    }
    impl Drop for TempRepo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn parses_all_bullet_markers_and_states() {
        let md = "- [x] a\n* [X] b\n+ [ ] c\n  - [x] d\n- [x완료] 무관\n- []빈칸없음\n일반 줄";
        assert_eq!(parse_markdown_checkboxes(md), (3, 4));
    }

    #[test]
    fn empty_and_no_checkbox_content() {
        assert_eq!(parse_markdown_checkboxes(""), (0, 0));
        assert_eq!(parse_markdown_checkboxes("# 제목\n본문만"), (0, 0));
    }

    #[test]
    fn fenced_code_block_checkboxes_ignored() {
        let md = "- [x] 완료\n```rust\n- [ ] 코드 안 미완\n- [x] 코드 안 완료\n```\n- [ ] 남은 것\n~~~\n- [x] 틸데 펜스 안\n~~~\n";
        assert_eq!(parse_markdown_checkboxes(md), (1, 2));
    }

    #[test]
    fn unclosed_fence_swallows_rest() {
        let md = "- [x] a\n```\n- [ ] 무한 펜스";
        assert_eq!(parse_markdown_checkboxes(md), (1, 1));
    }

    #[test]
    fn bullet_requires_whitespace_before_bracket() {
        let md = "-[x] 붙은 경우\n- [x] 정상";
        assert_eq!(parse_markdown_checkboxes(md), (1, 1));
    }

    #[test]
    fn root_priority_order_respected() {
        let repo = TempRepo::new("prio");
        // 낮은 우선순위 파일이 더 '최신'이어도 TODO.md가 이긴다.
        repo.write("PLAN.md", "- [x] p\n");
        repo.write("todo.md", "- [x] t1\n- [ ] t2\n");
        repo.write("TODO.md", "- [x] one\n- [ ] two\n- [ ] three\n");
        let tp = read_repo_task_progress(&repo.0).unwrap();
        assert_eq!(
            tp,
            TaskProgress {
                source_name: "TODO.md".to_string(),
                done: 1,
                total: 3,
                pct: 33,
                items: vec![
                    TaskItem { text: "one".to_string(), done: true },
                    TaskItem { text: "two".to_string(), done: false },
                    TaskItem { text: "three".to_string(), done: false },
                ]
            }
        );
    }

    #[test]
    fn items_keep_file_order_text_and_done_flag() {
        let md = "# 제목\n- [x] 로그인 API  \n- [ ] **회원가입** 페이지\n  * [X] 중첩 항목\n+ [ ]플러스 불릿도 공백 없는 본문까지 체크박스\n-[x]공백 없음은 아님\n- [y] 알 수 없는 표시\n```md\n- [ ] 펜스 안은 무시\n```\n- [ ]마지막";
        let tp_items = scan_checklist(md);
        assert_eq!(
            tp_items,
            vec![
                TaskItem { text: "로그인 API".to_string(), done: true },
                TaskItem { text: "**회원가입** 페이지".to_string(), done: false },
                TaskItem { text: "중첩 항목".to_string(), done: true },
                TaskItem { text: "플러스 불릿도 공백 없는 본문까지 체크박스".to_string(), done: false },
                TaskItem { text: "마지막".to_string(), done: false },
            ]
        );
        assert_eq!(parse_markdown_checkboxes(md), (2, 5));
    }

    #[test]
    fn items_are_capped_but_counts_stay_exact() {
        let mut md = String::new();
        for i in 0..(MAX_ITEMS + 7) {
            md.push_str(if i % 2 == 0 { "- [x] " } else { "- [ ] " });
            md.push_str(&i.to_string());
            md.push('\n');
        }
        let repo = TempRepo::new("cap");
        repo.write("TODO.md", &md);
        let tp = read_repo_task_progress(&repo.0).unwrap();
        assert_eq!(tp.total, MAX_ITEMS + 7);
        assert_eq!(tp.done, (MAX_ITEMS + 7 + 1) / 2);
        assert_eq!(tp.items.len(), MAX_ITEMS);
        assert_eq!(tp.items.last().unwrap().text, (MAX_ITEMS - 1).to_string());
    }

    #[test]
    fn item_text_truncates_on_char_boundary() {
        let long = "가".repeat(MAX_ITEM_TEXT_CHARS + 10);
        assert_eq!(item_text(&long).chars().count(), MAX_ITEM_TEXT_CHARS);
        assert_eq!(item_text("  짧음  "), "짧음");
    }

    #[test]
    fn falls_back_to_subdir_newest_mtime() {
        let repo = TempRepo::new("subdir");
        repo.write("todo/old.md", "- [ ] 옛날\n");
        let newest = repo.write("todo/sprint.md", "- [x] s1\n- [x] s2\n- [ ] s3\n- [ ] s4\n");
        // sprint.md를 명시적으로 더 최신으로 만든다.
        let now = SystemTime::now();
        let later = now + std::time::Duration::from_secs(3600);
        fs::File::options()
            .write(true)
            .open(&newest)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let tp = read_repo_task_progress(&repo.0).unwrap();
        assert_eq!(
            tp,
            TaskProgress {
                source_name: "todo/sprint.md".to_string(),
                done: 2,
                total: 4,
                pct: 50,
                items: vec![
                    TaskItem { text: "s1".to_string(), done: true },
                    TaskItem { text: "s2".to_string(), done: true },
                    TaskItem { text: "s3".to_string(), done: false },
                    TaskItem { text: "s4".to_string(), done: false },
                ]
            }
        );
    }

    #[test]
    fn empty_repo_returns_none() {
        let repo = TempRepo::new("empty");
        assert_eq!(read_repo_task_progress(&repo.0), None);
    }

    #[test]
    fn checkbox_free_files_are_skipped() {
        let repo = TempRepo::new("nocheck");
        repo.write("TODO.md", "# 체크박스 없음\n그냥 본문\n");
        repo.write("todo/a.md", "본문만\n");
        assert_eq!(read_repo_task_progress(&repo.0), None);
    }

    #[test]
    fn pct_never_exceeds_100() {
        let md = "- [x] a\n- [x] b\n"; // 100%
        let (done, total) = parse_markdown_checkboxes(md);
        let pct = ((done * 100) / total).min(100) as u8;
        assert_eq!(pct, 100);
    }

    #[test]
    fn read_only_never_creates_files() {
        let repo = TempRepo::new("ro");
        assert!(read_repo_task_progress(&repo.0).is_none());
        // 후보 파일/디렉터리가 하나도 생기지 않았는지 확인.
        for rel in ROOT_CANDIDATES {
            assert!(!repo.0.join(rel).exists(), "{} 생성됨", rel);
        }
        for rel in SUBDIR_CANDIDATES {
            assert!(!repo.0.join(rel).exists(), "{} 생성됨", rel);
        }
    }
}
