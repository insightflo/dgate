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
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// 대시보드에 목록으로 보여주는 체크박스 항목 하나.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskItem {
    /// `]` 뒤 본문(앞뒤 공백 제거, 최대 [`MAX_ITEM_TEXT_CHARS`]).
    pub text: String,
    pub done: bool,
}

/// 할 일 항목 정렬 키 — `P0-1`·`P1-12` 같은 ID는 (그룹 접두, 그룹 번호, 항목 번호)로, ID가 없는 항목은
/// 파일 순서 그대로 뒤로 보낸다(첫 원소 1). 대시보드 목록이 파일의 뒤섞인 순서 대신 등급·번호 순으로 보이게 한다.
pub fn task_sort_key(text: &str, file_idx: usize) -> (u8, String, u32, u32, usize) {
    // 앞의 마크다운 장식(`**P0-1**`, `` `P1-2` ``, `_P2_3`)·상태 이모지·브래킷을 벗긴다.
    let t = text.trim_start_matches(|c: char| {
        c.is_whitespace() || matches!(c, '*' | '_' | '`' | '~' | '-' | '⬜' | '✅' | '☑' | '☐' | '🔄' | '[' | ']' | '>' | '#')
    });
    let bytes = t.as_bytes();
    let mut i = 0;
    while i < bytes.len() && (bytes[i].is_ascii_alphabetic() || bytes[i] >= 0x80) {
        i += 1;
    }
    let (group, rest) = t.split_at(i);
    let mut j = 0;
    let gnum: u32 = rest[..]
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .map(|b| (b - b'0') as u32)
        .fold(0, |acc, d| acc.saturating_mul(10).saturating_add(d));
    while j < rest.len() && rest.as_bytes()[j].is_ascii_digit() {
        j += 1;
    }
    let after = &rest[j..];
    let item_digits: Vec<u8> = after
        .trim_start_matches(['-', '_', '.', ':', ')'])
        .bytes()
        .take_while(|b| b.is_ascii_digit())
        .collect();
    let item_num: u32 = item_digits.iter().fold(0, |acc, &b| acc.saturating_mul(10).saturating_add((b - b'0') as u32));
    // ID로 인정하려면 그룹 접두 뒤에 번호가 있어야 한다(`P0-1`, `P-2`, `A3`). `메모: 확인` 같은 줄은 아니다.
    let has_id = !group.is_empty() && (j > 0 || !item_digits.is_empty());
    if has_id {
        (0, group.to_lowercase(), gnum, item_num, file_idx)
    } else {
        (1, String::new(), 0, 0, file_idx)
    }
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

impl TaskProgress {
    /// 목록용 항목 — 등급·번호 순(`P0-1, P0-2, … P1-1`), ID 없는 항목은 파일 순서로 뒤에.
    pub fn sorted_items(&self) -> Vec<&TaskItem> {
        let mut idx: Vec<usize> = (0..self.items.len()).collect();
        idx.sort_by_key(|&i| task_sort_key(&self.items[i].text, i));
        idx.into_iter().map(|i| &self.items[i]).collect()
    }
}

/// 읽기전용 파일 읽기 상한(바이트) — 1MiB 초과 시 파일 뒤쪽 1MiB(최신 항목)를 읽는다.
const MAX_READ_BYTES: usize = 1024 * 1024;
/// 하위 디렉터리 1개당 스캔 최대 파일 수.
const MAX_FILES_PER_DIR: usize = 32;
/// 목록으로 보관할 최대 항목 수.
///
/// 개수(done/total)는 상관없이 전체를 세고, 이 상한을 넘는 항목은 파일 뒤쪽부터 목록에서 빠진다.
/// 할 일 파일은 보통 끝쪽에 미완료 항목이 쌓이므로 상한이 낮으면 미완료가 목록에서 사라진다
/// (500일 때 561건 파일에서 미완료 7건이 전부 빠졌던 사례).
/// 항목 1건은 제목을 [`MAX_ITEM_TEXT_CHARS`]로 잘라 보내므로 크기가 묶여 있고, 읽기 상한
/// ([`MAX_READ_BYTES`]) 1MiB 안에서는 약 2,700건을 넘지 못한다 — 5,000은 사실상 읽은 전부를 보낸다는 뜻이다.
/// 빠지는 경우에도 조용히 사라지지 않도록 웹 JSON에 빠진 개수(`omitted`)를 함께 싣는다.
const MAX_ITEMS: usize = 5000;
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

/// 체크박스 없이 상태 이모지로 쓰는 줄도 항목으로 본다 — `✅ **P0-1** 제목…` / `🔄 **P0-6c** …` / `⬜ **P0-7** …`.
/// ✅·☑ = 완료, 🔄(진행)·⬜·🔲 = 미완료. 이모지 뒤에 제목이 와야 하고, 본문은 그대로 `]` 뒤 본문 자리에 들어간다.
fn parse_status_line(line: &str) -> Option<(bool, &str)> {
    let t = line.trim_start();
    const DONE: &[&str] = &["✅", "☑"];
    const OPEN: &[&str] = &["🔄", "⬜", "🔲"];
    let (done, rest) = if let Some(r) = DONE.iter().find_map(|m| t.strip_prefix(m)) {
        (true, r)
    } else {
        (false, OPEN.iter().find_map(|m| t.strip_prefix(m))?)
    };
    let body = rest.trim_start();
    // 제목 없이 이모지만 있는 줄(범례 등)은 항목이 아니다.
    if body.is_empty() || body.starts_with('|') {
        return None;
    }
    Some((done, body))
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
        let parsed = parse_checkbox_line(line).or_else(|| parse_status_line(line));
        if let Some((done, body)) = parsed {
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
/// `sdd-tool` 산출물 디렉터리(`.sdd/specs/<feature>/tasks.md`, `.sdd/changes/CHG-xxx/tasks.md`).
const SDD_DIR: &str = ".sdd";
const SDD_MAX_DEPTH: usize = 4;

/// `path` 파일을 읽기전용으로 열어 최대 64KiB까지만 읽고 진행률을 계산.
/// 체크박스가 하나도 없으면(total == 0) None.
/// 저장소 기준 상대경로는 웹·비교 편의상 `/`로 통일한다(Windows `\` 혼재 방지). 절대경로는 그대로.
fn normalize_source_name(source_name: &str) -> String {
    let s = source_name.strip_prefix(r"\\?\").unwrap_or(source_name);
    if Path::new(s).is_absolute() {
        s.replace('\\', "/")
    } else {
        s.replace('\\', "/")
    }
}

fn progress_from_file(path: &Path, source_name: &str) -> Option<TaskProgress> {
    let mut file = fs::File::open(path).ok()?;
    let file_len = file.metadata().ok().map(|m| m.len()).unwrap_or(0);
    let truncated_head = file_len > MAX_READ_BYTES as u64;
    if truncated_head {
        let _ = file.seek(SeekFrom::Start(file_len - MAX_READ_BYTES as u64));
    }
    let cap = (file_len as usize).min(MAX_READ_BYTES);
    let mut buf = vec![0u8; cap.max(1)];
    let mut n = 0usize;
    loop {
        if n == buf.len() {
            if buf.len() >= MAX_READ_BYTES {
                break;
            }
            buf.resize((buf.len() * 2).min(MAX_READ_BYTES), 0);
        }
        let read = file.read(&mut buf[n..]).ok()?;
        if read == 0 {
            break;
        }
        n += read;
    }
    buf.truncate(n);
    let slice = if truncated_head {
        // 뒤쪽 1MiB를 읽었을 때 첫 불완전 줄을 건너뛰어 UTF-8·체크박스 오파싱 방지.
        match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => &buf[pos + 1..],
            None => &buf[..],
        }
    } else {
        &buf[..]
    };
    let content = String::from_utf8_lossy(slice);
    let mut items = scan_checklist(&content);
    let total = items.len();
    if total == 0 {
        return None;
    }
    let done = items.iter().filter(|item| item.done).count();
    let pct = ((done * 100) / total).min(100) as u8;
    items.truncate(MAX_ITEMS);
    Some(TaskProgress {
        source_name: normalize_source_name(source_name),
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

/// `.sdd/` 아래 중첩된 `.md` 파일 수집(깊이 상한 `SDD_MAX_DEPTH`, `tasks.md` 우선 · 최신 mtime 순).
fn newest_sdd_md_files(root: &Path) -> Vec<(bool, SystemTime, PathBuf)> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<(bool, SystemTime, PathBuf)>) {
        if depth > SDD_MAX_DEPTH || out.len() >= MAX_FILES_PER_DIR * 4 {
            return;
        }
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                walk(&path, depth + 1, out);
            } else if meta.is_file()
                && path.extension().and_then(|e| e.to_str()) == Some("md")
            {
                let is_tasks = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.eq_ignore_ascii_case("tasks.md"))
                    .unwrap_or(false);
                if let Ok(mtime) = meta.modified() {
                    out.push((is_tasks, mtime, path));
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(root, 0, &mut out);
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.cmp(&a.1)).then_with(|| a.2.cmp(&b.2)));
    out.truncate(MAX_FILES_PER_DIR);
    out
}

/// 레포 디렉터리에서 태스크 진행률을 찾는다 — 엄격 읽기전용.
///
/// 우선순위: ① 루트 `TODO.md`→`todo.md`→`TASKS.md`→`PLAN.md`→`plan.md`→
/// `.herdr/plan.md` ② `.todo-flow/`·`todo/` 안의 최신 mtime `.md`
/// ③ `.sdd/`(`sdd-tool`) 아래 `tasks.md` 우선·최신 mtime `.md`.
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
    // 2) 하위 디렉터리(.todo-flow, todo) — 최신 mtime .md 먼저.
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
    // 3) sdd-tool `.sdd/` — `tasks.md` 우선, 최신 mtime 순.
    let sdd_root = repo_dir.join(SDD_DIR);
    if sdd_root.is_dir() {
        for (_, _, path) in newest_sdd_md_files(&sdd_root) {
            let rel = path
                .strip_prefix(repo_dir)
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.to_string_lossy().into_owned());
            if let Some(p) = progress_from_file(&path, &rel) {
                return Some(p);
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// 사용자 지정 위치(저장소 루트 기준 상대 경로·폴더·글롭)
// ---------------------------------------------------------------------------

const MAX_WALK_DEPTH: usize = 12;
const MAX_WALK_ENTRIES: usize = 50_000;
const MAX_CANDIDATES: usize = 256;
/// 탐색에서 건너뛰는 디렉터리(의존성·빌드 산출물·git 내부).
const SKIP_DIRS: [&str; 4] = [".git", "node_modules", "target", ".venv"];

/// 위치 규칙 검증. 저장소 루트 기준 상대경로(`..` 금지) 또는 절대경로(다른 폴더의 파일을 직접 가리킴).
/// 비어 있으면 Err.
pub fn validate_task_location_spec(spec: &str) -> Result<(), &'static str> {
    let spec = spec.trim();
    if spec.is_empty() {
        return Err("todo spec must not be empty");
    }
    let p = Path::new(spec);
    if !p.is_absolute() && p.components().any(|c| matches!(c, std::path::Component::ParentDir)) {
        return Err("todo spec must not contain '..'");
    }
    Ok(())
}

/// 글롯 메타문자가 없는 앞쪽 경로 세그먼트까지를 잘라 `(기준 디렉터리, 나머지 패턴)`으로 나눈다.
/// `/a/b/**/*.md` → (`/a/b`, `**/*.md`). 상수뿐이면 나머지는 빈 문자열(폴더 전체).
fn split_literal_prefix(spec: &str) -> (PathBuf, String) {
    let mut base = PathBuf::new();
    let mut rest: Vec<&str> = Vec::new();
    let mut in_rest = false;
    for seg in spec.split('/').filter(|s| !s.is_empty()) {
        if in_rest || seg.contains('*') || seg.contains('?') {
            in_rest = true;
            rest.push(seg);
        } else if base.as_os_str().is_empty() {
            // Windows 드라이브 접두(`C:`)는 그 자체로는 구분자가 없어 `join`이 `C:Users`를 만든다 — `/`를 붙여 둔다.
            base = if seg.len() == 2 && seg.ends_with(':') { PathBuf::from(format!("{seg}/")) } else { PathBuf::from(seg) };
            if spec.starts_with('/') {
                base = Path::new("/").join(seg);
            }
        } else {
            base = base.join(seg);
        }
    }
    (base, rest.join("/"))
}

/// 한 경로 구성요소 안의 `*`(0개 이상 문자)·`?`(1 문자) 매칭. 글롭 메타문자가 없으면 완전 일치.
fn segment_match(pat: &str, s: &str) -> bool {
    let (p, s) = (pat.as_bytes(), s.as_bytes());
    if !pat.contains('*') && !pat.contains('?') {
        return pat.as_bytes() == s;
    }
    // 반복적 와일드카드 매칭(Backtracking 없이 star 인덱스로 처리).
    let (mut pi, mut si) = (0, 0);
    let (mut star, mut ss) = (usize::MAX, 0);
    while si < s.len() {
        if pi < p.len() && (p[pi] == b'?' || p[pi] == s[si]) {
            pi += 1;
            si += 1;
        } else if pi < p.len() && p[pi] == b'*' {
            star = pi;
            ss = si;
            pi += 1;
        } else if star != usize::MAX {
            pi = star + 1;
            ss += 1;
            si = ss;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == b'*' {
        pi += 1;
    }
    pi == p.len()
}

/// `/` 구분 글롭 패턴과 상대 경로 매칭. `**`는 0개 이상 디렉터리 단계. `?`는 바이트 단위라
/// 한글 등 멀티바이트 이름에는 쓰지 않는다(`*`로 충분).
fn glob_match(pattern: &str, rel: &str) -> bool {
    let pat: Vec<&str> = pattern.split('/').filter(|s| !s.is_empty()).collect();
    let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty()).collect();
    fn go(pat: &[&str], segs: &[&str]) -> bool {
        match pat.split_first() {
            None => segs.is_empty(),
            Some((&"**", rest)) => {
                // `**`는 여기서 끝(모두 일치)하거나 한 단계씩 흡수한다.
                (0..=segs.len()).any(|k| go(rest, &segs[k..]))
            }
            Some((&p, rest)) => match segs.split_first() {
                Some((&s, srest)) if segment_match(p, s) => go(rest, srest),
                _ => false,
            },
        }
    }
    go(&pat, &segs)
}

/// `base` 아래에서 규칙(`base` 기준)에 걸리는 마크다운 파일을 수정시각 내림차순으로 모은다(읽기전용).
/// 규칙이 가리키는 것이 파일이면 그 파일 하나, 아니면 글롭/폴더로 재귀 탐색한다.
fn collect_candidate_files(base: &Path, spec: &str) -> Vec<(SystemTime, PathBuf)> {
    // 글롭 없이 파일 하나를 직접 가리키면 base가 그 파일이다. `join("")`은 뒤에 구분자를 붙여
    // 일반 파일의 stat이 실패하므로(ENOTDIR) 그대로 쓴다.
    let direct = if spec.is_empty() { base.to_path_buf() } else { base.join(spec) };
    if direct.is_file() {
        return vec![(direct.metadata().and_then(|m| m.modified()).unwrap_or(SystemTime::UNIX_EPOCH), direct)];
    }
    // 폴더면 그 아래 전체(재귀)의 마크다운이 대상이다.
    let spec = if spec.is_empty() || direct.is_dir() { if spec.is_empty() { "**/*.md".to_string() } else { format!("{spec}/**/*.md") } } else { spec.to_string() };
    // 패턴 앞쪽의 상수 구성요소(`artifacts/**/*.md`의 `artifacts`)는 곧바로 내려간다 —
    // 큰 저장소에서 무관한 폴더(보고서 덤프 등)까지 훑다가 탐색 상한에 걸리는 일을 막는다.
    let mut start = base.to_path_buf();
    for seg in spec.split('/').filter(|s| !s.is_empty()) {
        if seg.contains('*') || seg.contains('?') {
            break;
        }
        start = start.join(seg);
    }
    if !start.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut stack = vec![(start, 0usize)];
    let mut visited = 0usize;
    'walk: while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_WALK_DEPTH {
            continue;
        }
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        // 이름순 정렬 — 탐색 상한에 걸려도 어떤 폴더를 먼저 보는지 결정적이게.
        let mut entries: Vec<_> = entries.flatten().collect();
        entries.sort_by_key(|e| e.file_name());
        for entry in entries {
            visited += 1;
            if visited > MAX_WALK_ENTRIES {
                break 'walk;
            }
            let path = entry.path();
            let Ok(ftype) = entry.file_type() else { continue };
            if ftype.is_symlink() {
                continue;
            }
            if ftype.is_dir() {
                let name = entry.file_name();
                let name = name.to_string_lossy();
                if SKIP_DIRS.contains(&name.as_ref()) {
                    continue;
                }
                stack.push((path, depth + 1));
                continue;
            }
            if !ftype.is_file() || path.extension().and_then(|e| e.to_str()) != Some("md") {
                continue;
            }
            // 매칭은 base 기준(패턴에는 상수 접두사가 그대로 들어 있다).
            let Ok(rel) = path.strip_prefix(base) else { continue };
            let rel = rel.to_string_lossy().replace('\\', "/");
            if !glob_match(&spec, &rel) {
                continue;
            }
            if let Ok(mtime) = entry.metadata().and_then(|m| m.modified()) {
                out.push((mtime, path));
            }
        }
    }
    out.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    out.truncate(MAX_CANDIDATES);
    out
}

/// 사용자가 지정한 위치 규칙으로 할 일을 읽는다 — 엄격 읽기전용, 파일 생성/쓰기 0.
/// 규칙은 저장소 루트 기준 상대 경로·폴더·글롭(`artifacts/**/*.md`). 걸린 파일 중 수정시각 최신 순으로
/// 체크박스가 있는(total > 0) 첫 파일. `source_name`은 저장소 루트 기준 상대 경로.
pub fn read_task_progress_at(repo_dir: &Path, spec: &str) -> Result<Option<TaskProgress>, &'static str> {
    validate_task_location_spec(spec)?;
    let spec = expand_home_in_spec(&spec.replace('\\', "/"));
    // 절대경로면 그 자체가 기준(다른 폴더의 할 일을 이 저장소 블록에 붙인다). 상대경로면 저장소 루트 기준.
    let (base, pattern) = if Path::new(&spec).is_absolute() {
        let (base, rest) = split_literal_prefix(&spec);
        if !base.exists() {
            return Ok(None);
        }
        (base, rest)
    } else {
        (repo_dir.to_path_buf(), spec.clone())
    };
    Ok(collect_candidate_files(&base, &pattern).into_iter().find_map(|(mtime, path)| {
        let rel = path.strip_prefix(&base).ok()?.to_string_lossy().replace('\\', "/");
        // 상대 규칙이면 저장소 기준 상대경로, 절대 규칙이면 실제 절대경로(기준 폴더 + 나머지)로 표시한다.
        let label = if Path::new(&spec).is_absolute() {
            if rel.is_empty() { base.display().to_string() } else { format!("{}/{}", base.display(), rel) }.replace("//", "/")
        } else {
            rel
        };
        progress_from_file(&path, &format!("{label} ({})", format_mtime_short(mtime)))
    }))
}

pub const TODO_PATH_FILE: &str = ".herdr/todo-path";

/// `<repo>/.herdr/todo-path`에 저장된 위치 규칙(첫 비공백 줄)을 읽고 검증한다.
/// 없거나 비어 있거나 규칙이 잘못됐으면 `None`(기본 자동감지 경로 사용).
pub fn read_todo_location_file(repo_dir: &Path) -> Option<String> {
    let raw = fs::read_to_string(repo_dir.join(TODO_PATH_FILE)).ok()?;
    let line = raw.lines().find(|l| !l.trim().is_empty())?.trim();
    if validate_task_location_spec(line).is_ok() {
        Some(line.to_string())
    } else {
        None
    }
}

/// 저장소의 유효 할 일 진행률을 조회한다 — `.herdr/todo-path`가 있으면 그 규칙을, 없으면 기본 후보를 읽는다.
/// 반환: `(설정된 todo-path 규칙, 찾은 TaskProgress)`. 엄격 읽기전용.
pub fn read_effective_task_progress(repo_dir: &Path) -> (Option<String>, Option<TaskProgress>) {
    match read_todo_location_file(repo_dir) {
        Some(spec) => {
            let tp = read_task_progress_at(repo_dir, &spec).ok().flatten();
            (Some(spec), tp)
        }
        None => (None, read_repo_task_progress(repo_dir)),
    }
}

/// `<repo>/.herdr/todo-path`에 위치 규칙을 원자적으로 쓴다(임시 파일 → rename).
pub fn write_todo_location_file(repo_dir: &Path, spec: &str) -> Result<String, String> {
    let trimmed = spec.trim();
    validate_task_location_spec(trimmed).map_err(|e| e.to_string())?;
    let dir = repo_dir.join(".herdr");
    fs::create_dir_all(&dir).map_err(|e| format!(".herdr 생성 실패: {e}"))?;
    let target = dir.join("todo-path");
    let tmp = dir.join(format!(".todo-path.tmp-{}", std::process::id()));
    if let Err(e) = fs::write(&tmp, format!("{trimmed}\n")) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("todo-path 쓰기 실패: {e}"));
    }
    if let Err(e) = fs::rename(&tmp, &target) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("todo-path 적용 실패: {e}"));
    }
    Ok(trimmed.to_string())
}

/// 저장소 기준 상대 경로(`/` 구분)가 기본 자동감지 후보(`ROOT_CANDIDATES`·`.todo-flow/`·`todo/`·`.sdd/`)인지 판별.
pub fn is_auto_detected_todo_rel(rel_slash: &str) -> bool {
    let rel = rel_slash.trim_start_matches("./");
    if ROOT_CANDIDATES.contains(&rel) {
        return true;
    }
    for dir in SUBDIR_CANDIDATES {
        if let Some(rest) = rel.strip_prefix(dir).and_then(|r| r.strip_prefix('/')) {
            if !rest.contains('/') && rest.to_ascii_lowercase().ends_with(".md") {
                return true;
            }
        }
    }
    if let Some(rest) = rel.strip_prefix(SDD_DIR).and_then(|r| r.strip_prefix('/')) {
        let depth = rest.split('/').count().saturating_sub(1);
        if depth <= SDD_MAX_DEPTH && rest.to_ascii_lowercase().ends_with(".md") {
            return true;
        }
    }
    false
}

/// 비표준 위치에 새로 작성된 마크다운 파일이 체크박스 TODO 문서이면 `<repo>/.herdr/todo-path`에 자동 등록한다.
///
/// 안전 조건:
/// - 이미 `.herdr/todo-path`가 유효하게 설정돼 있으면 절대 덮어쓰지 않고 `None` 반환.
/// - 기본 자동감지 경로(`TODO.md`, `.sdd/`, `.todo-flow/`, `todo/` 등)는 등록 불필요 → `None`.
/// - `.git/`·`.herdr/`·`node_modules/`·`target/`·`.venv/` 내부는 무시.
/// - 파일명(stem)에 `todo` 또는 `tasks`(대소문자 무시)가 포함된 `.md`이고, 실제 체크박스/상태 항목이 1건 이상일 때만 등록.
pub fn maybe_auto_register_todo_location(repo_dir: &Path, written_file: &Path) -> Option<String> {
    let canon_repo = fs::canonicalize(repo_dir).ok()?;
    if read_todo_location_file(&canon_repo).is_some() {
        return None;
    }
    let resolved = if written_file.is_absolute() {
        written_file.to_path_buf()
    } else {
        canon_repo.join(written_file)
    };
    let canon_file = fs::canonicalize(&resolved).ok()?;
    if !canon_file.is_file() {
        return None;
    }
    let rel = canon_file.strip_prefix(&canon_repo).ok()?;
    let rel_str = rel.to_string_lossy().replace('\\', "/");
    if rel_str.is_empty() || is_auto_detected_todo_rel(&rel_str) {
        return None;
    }
    let first_seg = rel_str.split('/').next().unwrap_or("");
    if first_seg == ".herdr" || SKIP_DIRS.contains(&first_seg) {
        return None;
    }
    let ext_is_md = canon_file
        .extension()
        .and_then(|e| e.to_str())
        .is_some_and(|e| e.eq_ignore_ascii_case("md"));
    if !ext_is_md {
        return None;
    }
    let stem_lower = canon_file
        .file_stem()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase())?;
    if !(stem_lower.contains("todo") || stem_lower.contains("tasks")) {
        return None;
    }
    // 실제 체크박스/상태 항목이 1건 이상 있어야 TODO 파일로 인정한다.
    progress_from_file(&canon_file, &rel_str)?;
    write_todo_location_file(&canon_repo, &rel_str).ok()
}

/// `~` 또는 `~/...`로 시작하는 규칙을 홈 디렉터리 절대경로로 바꾼다. HOME을 못 읽으면 원문 그대로
/// (저장소 루트 기준 상대경로로 취급) 되돌려 호출자가 기존 경로로 처리하게 한다.
pub fn expand_home_in_spec(spec: &str) -> String {
    let s = spec.trim();
    if s == "~" || s.starts_with("~/") {
        if let Ok(home) = std::env::var("HOME") {
            let home = home.trim_end_matches('/');
            if !home.is_empty() {
                return format!("{}{}", home, &s[1..]);
            }
        }
    }
    s.to_string()
}

fn format_mtime_short(t: SystemTime) -> String {
    // 날짜만(시각대 미상 — 표시용): 유닉스 초를 YYYY-MM-DD로 환산하는 간단 산술.
    let secs = t.duration_since(SystemTime::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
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
    fn expands_leading_tilde_to_home() {
        match std::env::var("HOME") {
            Ok(home) if !home.is_empty() => {
                let expect = format!("{}/a/b.md", home.trim_end_matches('/'));
                assert_eq!(expand_home_in_spec("~/a/b.md"), expect);
                assert_eq!(expand_home_in_spec(" ~/a/b.md "), expect);
                assert_eq!(expand_home_in_spec("~"), home.trim_end_matches('/'));
            }
            _ => assert_eq!(expand_home_in_spec("~/a/b.md"), "~/a/b.md"),
        }
        // ~가 앞이 아니면 그대로(저장소 상대경로의 일부일 뿐).
        assert_eq!(expand_home_in_spec("a/~/b.md"), "a/~/b.md");
        assert_eq!(expand_home_in_spec("~user/x"), "~user/x");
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
    fn status_emoji_lines_count_as_items() {
        // 체크박스 없이 ✅/🔄/⬜ 상태 이모지로 쓰 TODO — ✅만 완료, 나머지는 미완료.
        let md = "# 제목\n상태 표기: ✅ 완료 / 🔄 진행 / ⬜ 대기\n\n✅ **P0-1** 토큰 최소화 실연결\n\n🔄 **P0-6c** 최종 통합 — PR #1142\n- 내용: 하위 불릿(항목 아님)\n\n⬜ **P0-7** recovery card 수정\n\n```\n✅ **P9-9** 펜스 안이라 무시\n```\n✅\n";
        assert_eq!(parse_markdown_checkboxes(md), (1, 3));
        let items = scan_checklist(md);
        assert_eq!(items[0].text, "**P0-1** 토큰 최소화 실연결");
        assert!(items[0].done && !items[1].done && !items[2].done);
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
    fn sort_key_groups_by_prefix_and_number() {
        let k = |t: &str, i| task_sort_key(t, i);
        assert_eq!(k("**P0-1** 토큰", 0), (0, "p".to_string(), 0, 1, 0));
        assert_eq!(k("`P1-2` x", 0), (0, "p".to_string(), 1, 2, 0));
        assert_eq!(k("P0-2  b", 1), (0, "p".to_string(), 0, 2, 1));
        assert_eq!(k("P1-12 c", 2), (0, "p".to_string(), 1, 12, 2));
        assert!(k("P0-10 x", 0) > k("P0-9 x", 0));
        assert!(k("P0-10 x", 0) < k("P1-1 x", 0));
        // ID 없는 항목은 뒤, 파일 순서 유지
        assert_eq!(k("메모: 확인", 5), (1, String::new(), 0, 0, 5));
        let tp = TaskProgress { source_name: "x".into(), done: 0, total: 4, pct: 0, items: vec![
            TaskItem { text: "P1-1 c".into(), done: false },
            TaskItem { text: "메모".into(), done: false },
            TaskItem { text: "P0-10 b".into(), done: false },
            TaskItem { text: "P0-2 a".into(), done: false },
        ] };
        let texts: Vec<&str> = tp.sorted_items().iter().map(|i| i.text.as_str()).collect();
        assert_eq!(texts, vec!["P0-2 a", "P0-10 b", "P1-1 c", "메모"]);
    }

    #[test]
    fn custom_location_spec_validation() {
        assert!(validate_task_location_spec("docs/todo.md").is_ok());
        assert!(validate_task_location_spec("artifacts/**/*.md").is_ok());
        assert!(validate_task_location_spec("  ").is_err());
        // 절대경로는 허용(다른 폴더의 파일을 직접 가리킨다).
        assert!(validate_task_location_spec("/abs/other/todo.md").is_ok());
        assert!(validate_task_location_spec("../other/todo.md").is_err());
        assert!(validate_task_location_spec("a/../../b.md").is_err());
    }

    #[test]
    fn glob_match_handles_double_star_and_wildcards() {
        assert!(glob_match("artifacts/**/*.md", "artifacts/2026/x/checklist.md"));
        assert!(glob_match("artifacts/**/*.md", "artifacts/checklist.md"));
        assert!(!glob_match("artifacts/**/*.md", "docs/checklist.md"));
        assert!(glob_match("*.md", "TODO.md"));
        assert!(!glob_match("*.md", "sub/TODO.md"));
        assert!(glob_match("docs/todo?.md", "docs/todo1.md"));
        assert!(!glob_match("docs/todo?.md", "docs/todo12.md"));
        assert!(glob_match("docs", "docs"));
        assert!(glob_match("docs/", "docs"));
    }

    #[test]
    fn custom_location_reads_newest_matching_file() {
        let repo = TempRepo::new("custom-loc");
        repo.write("TODO.md", "- [ ] 루트\n");
        repo.write("artifacts/2026-09-15-publishing/checklist.md", "- [x] p1\n- [ ] p2\n");
        let newer = repo.write("artifacts/2026-09-21-editor/brief.md", "- [ ] e1\n- [ ] e2\n- [x] e3\n");
        // 수정시각을 명시적으로 최신으로.
        let later = SystemTime::now() + std::time::Duration::from_secs(3600);
        let _ = fs::File::options().write(true).open(&newer).and_then(|f| f.set_modified(later));

        // 글롭 → 최신 1개(brief.md), source_name은 저장소 기준 상대경로.
        let p = read_task_progress_at(&repo.0, "artifacts/**/*.md").unwrap().unwrap();
        assert_eq!((p.done, p.total), (1, 3));
        assert!(p.source_name.starts_with("artifacts/2026-09-21-editor/brief.md"), "{}", p.source_name);
        // 폴더 → 재귀 최신 1개.
        let p = read_task_progress_at(&repo.0, "artifacts").unwrap().unwrap();
        assert_eq!((p.done, p.total), (1, 3));
        // 파일 직접 지정.
        let p = read_task_progress_at(&repo.0, "TODO.md").unwrap().unwrap();
        assert_eq!((p.done, p.total), (0, 1));
        // 걸리는 파일이 없거나 체크박스가 없으면 None.
        assert_eq!(read_task_progress_at(&repo.0, "nope/**/*.md").unwrap(), None);
        assert!(read_task_progress_at(&repo.0, "../x").is_err());
        // 절대경로: 저장소 밖 다른 폴더의 파일을 직접 가리킬 수 있다.
        let outside = TempRepo::new("custom-loc-outside");
        outside.write("plans/2026-11-29-backlog-todo.md", "- [x] o1\n- [x] o2\n- [ ] o3\n");
        let abs = outside.0.join("plans").join("*.md");
        let p = read_task_progress_at(&repo.0, abs.to_str().unwrap()).unwrap().unwrap();
        assert_eq!((p.done, p.total), (2, 3));
        let want = normalize_source_name(abs.parent().unwrap().to_str().unwrap());
        assert!(p.source_name.starts_with(&want), "{} not starting with {}", p.source_name, want);
        // 절대경로로 파일 하나를 직접 가리키는 경우(글롭 없음).
        let abs_file = outside.write("plans/2026-11-30-direct.md", "- [x] d1\n- [ ] d2\n");
        let p = read_task_progress_at(&repo.0, abs_file.to_str().unwrap()).unwrap().unwrap();
        assert_eq!((p.done, p.total), (1, 2));
        assert!(p.source_name.starts_with(&normalize_source_name(abs_file.to_str().unwrap())), "{}", p.source_name);
        let missing = outside.0.join("nope").join("*.md");
        assert_eq!(read_task_progress_at(&repo.0, missing.to_str().unwrap()).unwrap(), None);
        // 읽기전용 — 저장소에 새 파일이 생기지 않는다.
        assert!(!repo.0.join(".dgate-tmp").exists());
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
    fn auto_detects_sdd_tool_tasks_md() {
        let repo = TempRepo::new("sdd-tasks");
        // spec.md가 체크박스를 갖더라도 tasks.md가 우선 선택되어야 한다.
        repo.write(".sdd/specs/auth/spec.md", "- [ ] spec item\n");
        repo.write(".sdd/specs/auth/tasks.md", "- [x] init schema\n- [ ] add login\n- [ ] add tests\n");
        let tp = read_repo_task_progress(&repo.0).expect("should detect .sdd tasks.md");
        assert_eq!(tp.source_name, ".sdd/specs/auth/tasks.md");
        assert_eq!((tp.done, tp.total, tp.pct), (1, 3, 33));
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

    #[test]
    fn auto_registers_non_standard_todo_file_without_overwriting_existing() {
        let repo = TempRepo::new("auto-reg");
        // 1) 일반 문서(파일명에 todo/tasks 없음)는 체크박스가 있어도 자동 등록하지 않는다.
        repo.write("docs/notes.md", "- [ ] random checkbox\n");
        assert_eq!(
            maybe_auto_register_todo_location(&repo.0, &repo.0.join("docs/notes.md")),
            None
        );
        assert_eq!(read_todo_location_file(&repo.0), None);

        // 2) 기본 자동감지 경로(TODO.md)는 굳이 .herdr/todo-path에 기록하지 않는다.
        repo.write("TODO.md", "- [ ] root task\n");
        assert_eq!(
            maybe_auto_register_todo_location(&repo.0, &repo.0.join("TODO.md")),
            None
        );

        // 3) 체크박스가 없는 빈 todo 파일은 등록하지 않는다.
        repo.write("ops-notes/2026-12-17-todo.md", "# empty draft\n");
        assert_eq!(
            maybe_auto_register_todo_location(&repo.0, &repo.0.join("ops-notes/2026-12-17-todo.md")),
            None
        );

        // 4) 비표준 경로의 체크박스 TODO 파일은 자동 등록된다.
        repo.write(
            "ops-notes/2026-12-17-todo.md",
            "- [ ] first item\n- [x] done item\n",
        );
        let registered = maybe_auto_register_todo_location(
            &repo.0,
            Path::new("ops-notes/2026-12-17-todo.md"),
        );
        assert_eq!(registered.as_deref(), Some("ops-notes/2026-12-17-todo.md"));
        assert_eq!(
            read_todo_location_file(&repo.0).as_deref(),
            Some("ops-notes/2026-12-17-todo.md")
        );
        let (loc, tp) = read_effective_task_progress(&repo.0);
        assert_eq!(loc.as_deref(), Some("ops-notes/2026-12-17-todo.md"));
        assert_eq!(tp.unwrap().total, 2);

        // 5) 이미 .herdr/todo-path가 등록돼 있으면 다른 파일로 덮어쓰지 않는다.
        repo.write("docs/plans/second-todo.md", "- [ ] another\n");
        assert_eq!(
            maybe_auto_register_todo_location(&repo.0, &repo.0.join("docs/plans/second-todo.md")),
            None
        );
        assert_eq!(
            read_todo_location_file(&repo.0).as_deref(),
            Some("ops-notes/2026-12-17-todo.md")
        );
    }

    #[test]
    fn reads_open_items_past_64kib_in_large_todo_files() {
        let repo = TempRepo::new("large-todo");
        let mut md = String::with_capacity(90_000);
        for i in 0..200 {
            md.push_str(&format!(
                "- [x] OLD-{i:03} {}\n",
                "완료된 기존 작업 상세 기록 ".repeat(12)
            ));
        }
        md.push_str("- [ ] FOC-04 새 미완료 작업 1\n");
        md.push_str("- [ ] FOC-05 새 미완료 작업 2\n");
        assert!(md.len() > 64 * 1024, "test fixture must exceed 64KiB");
        repo.write("TODO.md", &md);
        let tp = read_repo_task_progress(&repo.0).expect("should parse large TODO.md");
        assert_eq!(tp.done, 200);
        assert_eq!(tp.total, 202);
        assert_eq!(tp.total - tp.done, 2);
        assert!(tp.items.iter().any(|it| !it.done && it.text.contains("FOC-04")));
    }
}
