//! 저장소별 자원 상한 — worktree 개수·쓰기 루트 화이트리스트 (`dg hook --guard`·`dg dispatch`가 읽는다).
//!
//! 설정 파일: `<repo>/.herdr/limits.json`
//! ```json
//! { "maxWorktrees": 5, "writeRoots": ["."] }
//! ```
//! - `maxWorktrees`(기본 5, env `DGATE_MAX_WORKTREES`로 덮어씀): `git worktree list --porcelain`의
//!   항목 수에서 메인 작업트리 1개를 뺀 값이 상한 이상이면 `git worktree add`를 거부한다.
//! - `writeRoots`(선택): 셸 명령의 쓰기 대상이 모든 루트 밖이면 거부한다. 루트는 저장소 루트 기준
//!   상대경로(`.` = 저장소 루트) 또는 절대경로. 시스템 임시 디렉터리는 항상 허용. 미설정이면 검사 끔.
//!
//! 쓰기 대상 추출은 보수적 휴리스틱이다(리다이렉트 `>`·`>>`, `tee`, `rm`·`mv`·`cp`·`mkdir`·`touch`·
//! `truncate`·`chmod`·`install`의 피연산자, `sed -i`). 완전한 셸 파서가 아니므로 애매하면 허용한다
//! — 이 가드는 "명백히 바깥 경로에 쓰는 명령"을 막는 1차 선이지 샌드박스가 아니다.

use std::path::{Component, Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub const DEFAULT_MAX_WORKTREES: u32 = 5;
pub const LIMITS_FILE: &str = ".herdr/limits.json";

/// `maxChangedFiles` 기본값 — HARNESS-D1 스코프 게이트(파이프라인 프리커밋) 상한.
fn default_max_changed_files() -> usize {
    5
}

/// serde 매핑 계약 — `maxWorktrees`/`writeRoots`/`maxChangedFiles` 카멜케이스 키를 그대로
/// 받고, 스네이크케이스 별칭도 허용한다(기존 수동 파서의 이중 키 호환 유지).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Limits {
    #[serde(rename = "maxWorktrees", alias = "max_worktrees")]
    pub max_worktrees: u32,
    /// `None`이면 쓰기 루트 검사 끔. `Some(vec![])`은 루트 없음(=저장소 밖 전부 거부)이 아니라
    /// 저장소 루트만 허용으로 해석한다.
    #[serde(rename = "writeRoots", alias = "write_roots")]
    pub write_roots: Option<Vec<String>>,
    /// HARNESS-D1 — 프리커밋 스코프 게이트가 허용하는 변경 파일 상한(기본 5, `< 1`은 1로 클램프).
    #[serde(
        rename = "maxChangedFiles",
        alias = "max_changed_files",
        default = "default_max_changed_files"
    )]
    pub max_changed_files: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            max_worktrees: DEFAULT_MAX_WORKTREES,
            write_roots: None,
            max_changed_files: default_max_changed_files(),
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct RepoLimits {
    /// 설정을 찾은 저장소 루트(`.herdr` 또는 `.git`이 있는 가장 가까운 상위 디렉터리)
    pub repo_root: PathBuf,
    pub limits: Limits,
    /// `.herdr/limits.json`을 실제로 읽었는가(없으면 기본값)
    pub from_file: bool,
}

impl Limits {
    pub fn parse_json(raw: &str) -> Option<Limits> {
        let v: serde_json::Value = serde_json::from_str(raw).ok()?;
        let max = v
            .get("maxWorktrees")
            .or_else(|| v.get("max_worktrees"))
            .and_then(serde_json::Value::as_u64)
            .map(|n| n.min(10_000) as u32)
            .unwrap_or(DEFAULT_MAX_WORKTREES);
        let write_roots = match v.get("writeRoots").or_else(|| v.get("write_roots")) {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Array(a)) => Some(
                a.iter()
                    .filter_map(|x| x.as_str())
                    .map(str::to_string)
                    .filter(|s| !s.trim().is_empty())
                    .collect(),
            ),
            Some(_) => return None,
        };
        // maxChangedFiles — `< 1`은 1로 클램프(0이면 모든 커밋이 차단되는 자기봉쇄 방지).
        let max_changed_files = v
            .get("maxChangedFiles")
            .or_else(|| v.get("max_changed_files"))
            .and_then(serde_json::Value::as_i64)
            .map(|n| if n < 1 { 1 } else { n as usize })
            .unwrap_or(default_max_changed_files());
        Some(Limits {
            max_worktrees: max,
            write_roots,
            max_changed_files,
        })
    }
}

/// `cwd`에서 위로 올라가 저장소 루트를 찾고 그 `.herdr/limits.json`을 읽는다.
/// 못 찾으면 `cwd`를 루트로 삼고 기본값(파일 없음)을 돌려준다 — 가드는 "저장소 밖"에서도 기본 상한을 쓴다.
pub fn load_for_cwd(cwd: &Path, env_max: Option<&str>) -> RepoLimits {
    // 상대 cwd는 절대경로로(거부 메시지·루트 비교에 쓴다) — 실패 시 주어진 경로 그대로
    let cwd = &std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    let repo_root = find_repo_root(cwd).unwrap_or_else(|| cwd.to_path_buf());
    let path = repo_root.join(LIMITS_FILE);
    let (mut limits, from_file) = match std::fs::read_to_string(&path)
        .ok()
        .and_then(|s| Limits::parse_json(&s))
    {
        Some(l) => (l, true),
        None => (Limits::default(), false),
    };
    if let Some(n) = env_max.and_then(|s| s.trim().parse::<u32>().ok()) {
        limits.max_worktrees = n;
    }
    RepoLimits {
        repo_root,
        limits,
        from_file,
    }
}

/// `.git`(파일·디렉터리 모두) 또는 `.herdr` 디렉터리가 있는 가장 가까운 상위 디렉터리.
pub fn find_repo_root(start: &Path) -> Option<PathBuf> {
    let mut cur = Some(start);
    while let Some(dir) = cur {
        if dir.join(".git").exists() || dir.join(".herdr").is_dir() {
            return Some(dir.to_path_buf());
        }
        cur = dir.parent();
    }
    None
}

/// `git worktree list --porcelain` 항목 수에서 메인 1개를 뺀 값. git 실패·시간 초과면 `None`(판정 보류).
pub fn count_extra_worktrees(repo_root: &Path) -> Option<usize> {
    let out = run_git(
        repo_root,
        &["worktree", "list", "--porcelain"],
        Duration::from_secs(3),
    )?;
    let n = out.lines().filter(|l| l.starts_with("worktree ")).count();
    Some(n.saturating_sub(1))
}

fn run_git(cwd: &Path, args: &[&str], timeout: Duration) -> Option<String> {
    let mut child = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        use std::io::Read;
        let mut s = String::new();
        let mut buf = stdout;
        let _ = buf.read_to_string(&mut s);
        s
    });
    let deadline = std::time::Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().ok().flatten() {
            if !status.success() {
                return None;
            }
            break;
        }
        if std::time::Instant::now() > deadline {
            let _ = child.kill();
            let _ = child.wait();
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    reader.join().ok()
}

/// 셸 명령 토큰에서 `git … worktree add`인지(별칭 없는 `git` 서브커맨드만 본다).
pub fn is_worktree_add_command(cmd: &str) -> bool {
    let tokens = shell_tokens(cmd);
    let mut iter = tokens.iter().peekable();
    while let Some(t) = iter.next() {
        if t == "git" {
            let mut saw_worktree = false;
            let mut skip_value = false;
            for nxt in iter.by_ref() {
                if skip_value {
                    skip_value = false;
                    continue;
                }
                if nxt.starts_with('-') {
                    // `-C <dir>`·`-c <k=v>`는 값을 하나 더 먹는다
                    skip_value = nxt == "-C" || nxt == "-c";
                    continue;
                }
                if !saw_worktree {
                    if nxt == "worktree" {
                        saw_worktree = true;
                        continue;
                    }
                    break;
                }
                return nxt == "add";
            }
        }
    }
    false
}

/// 간단한 셸 토큰화 — 작은·큰따옴표를 묶고 `;`·`&&`·`||`·`|`·개행을 구분자로 본다(서브셸 안은 펼치지 않는다).
pub fn shell_tokens(cmd: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut has = false;
    let mut chars = cmd.chars().peekable();
    while let Some(c) = chars.next() {
        match quote {
            Some(q) => {
                if c == q {
                    quote = None;
                } else {
                    cur.push(c);
                }
            }
            None => match c {
                '\'' | '"' => {
                    quote = Some(c);
                    has = true;
                }
                '\\' => {
                    if let Some(n) = chars.next() {
                        cur.push(n);
                    }
                    has = true;
                }
                ';' | '|' | '&' | '\n' | '\r' | '<' | '(' | ')' | '`' => {
                    if c == '|' || c == '&' {
                        // `>>`, `&&`, `||` 구분자 자체는 토큰 경계로만 쓴다
                    }
                    if has {
                        out.push(std::mem::take(&mut cur));
                        has = false;
                    }
                }
                c if c.is_whitespace() => {
                    if has {
                        out.push(std::mem::take(&mut cur));
                        has = false;
                    }
                }
                c => {
                    cur.push(c);
                    has = true;
                }
            },
        }
    }
    if has {
        out.push(cur);
    }
    out
}

/// 명령의 쓰기 대상 후보(원문 토큰) — 리다이렉트·`tee`·변경 계열 유틸리티 피연산자.
/// `>`는 [`shell_tokens`]가 구분자로 떼기 때문에 별도 스캔으로 잡는다.
fn write_target_tokens(cmd: &str) -> Vec<String> {
    let mut targets = Vec::new();
    // 1) 리다이렉트: `>`/`>>` 다음 토큰
    let re_redirect = regex::Regex::new(r">>?\s*([^\s;|&<>]+)").ok();
    if let Some(re) = re_redirect {
        for cap in re.captures_iter(cmd) {
            if let Some(m) = cap.get(1) {
                targets.push(m.as_str().to_string());
            }
        }
    }
    // 2) 명령 토큰: tee / rm / mv / cp / mkdir / touch / truncate / chmod / install / sed -i
    let tokens = shell_tokens(cmd);
    let mut i = 0;
    while i < tokens.len() {
        let base = tokens[i]
            .rsplit('/')
            .next()
            .unwrap_or(&tokens[i])
            .to_string();
        let mut j = i + 1;
        let mut operands: Vec<String> = Vec::new();
        let mut inline_sed = false;
        while j < tokens.len() {
            let t = &tokens[j];
            if t.starts_with('-') {
                if base == "sed" && (t == "-i" || t.starts_with("-i")) {
                    inline_sed = true;
                }
                j += 1;
                continue;
            }
            // 다음 명령 경계로 삼을 만한 토큰(또 다른 유틸리티/제어어)을 만나면 멈춘다
            if matches!(
                t.as_str(),
                "then"
                    | "do"
                    | "else"
                    | "fi"
                    | "done"
                    | "if"
                    | "for"
                    | "while"
                    | "cd"
                    | "sudo"
                    | "env"
                    | "xargs"
                    | "sh"
                    | "bash"
                    | "zsh"
            ) {
                break;
            }
            operands.push(t.clone());
            j += 1;
        }
        match base.as_str() {
            "tee" => targets.extend(operands),
            "rm" | "mkdir" | "touch" | "truncate" | "chmod" | "chown" => targets.extend(operands),
            "mv" | "cp" | "install" | "ln" => {
                if let Some(last) = operands.last() {
                    targets.push(last.clone());
                }
            }
            "sed" if inline_sed => {
                // sed -i <expr> <file…> — 첫 피연산자는 식, 나머지가 파일
                if operands.len() >= 2 {
                    targets.extend(operands.into_iter().skip(1));
                }
            }
            _ => {}
        }
        i = j.max(i + 1);
    }
    targets
}

/// 경로가 루트 중 하나 안에 있는가(정규화 비교). `~`·상대경로는 `cwd` 기준으로 해석한다.
fn path_within(target: &Path, roots: &[PathBuf]) -> bool {
    let abs = normalize_path(target);
    roots.iter().any(|r| abs.starts_with(normalize_path(r)))
}

/// `.`·`..`·빈 구성요소를 접은 절대경로(심볼릭 링크는 펴지 않는다 — 파일이 아직 없을 수 있음).
pub fn normalize_path(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolve_target(raw: &str, cwd: &Path) -> Option<PathBuf> {
    let raw = raw.trim().trim_matches(|c| c == '"' || c == '\'');
    if raw.is_empty()
        || raw == "/dev/null"
        || raw == "&1"
        || raw == "&2"
        || raw.starts_with("/dev/")
    {
        return None;
    }
    if raw == "~" || raw.starts_with("~/") {
        let home = dirs::home_dir()?;
        return Some(home.join(raw.trim_start_matches('~').trim_start_matches('/')));
    }
    if raw.starts_with('$') {
        // 환경변수 경로는 전개를 알 수 없어 판정 보류
        return None;
    }
    let p = Path::new(raw);
    Some(if p.is_absolute() {
        p.to_path_buf()
    } else {
        normalize_path(&cwd.join(p))
    })
}

/// 루트 목록 해석 — 저장소 루트 기준 상대경로, 시스템 임시 디렉터리 추가.
pub fn resolve_write_roots(repo_root: &Path, raw: &[String]) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = raw
        .iter()
        .map(|r| {
            let p = Path::new(r.trim());
            if p.is_absolute() {
                normalize_path(p)
            } else {
                normalize_path(&repo_root.join(p))
            }
        })
        .collect();
    if raw.is_empty() {
        roots.push(normalize_path(repo_root));
    }
    if let Some(t) = std::env::var_os("TMPDIR") {
        roots.push(normalize_path(Path::new(&t)));
    }
    roots.push(PathBuf::from("/tmp"));
    roots
}

/// 쓰기 대상 중 루트 밖인 것만 원문 그대로 돌려준다. 판정 보류(전개 불가 등)는 제외.
pub fn writes_outside_roots(cmd: &str, cwd: &Path, roots: &[PathBuf]) -> Vec<String> {
    write_target_tokens(cmd)
        .into_iter()
        .filter(|t| match resolve_target(t, cwd) {
            Some(p) => !path_within(&p, roots),
            None => false,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limits_json_parsing_and_env_override() {
        let l = Limits::parse_json(r#"{"maxWorktrees":3,"writeRoots":[".","../shared"]}"#).unwrap();
        assert_eq!(l.max_worktrees, 3);
        assert_eq!(
            l.write_roots.as_deref(),
            Some(&[".".to_string(), "../shared".to_string()][..])
        );
        assert_eq!(Limits::parse_json("garbage"), None);
        let d = Limits::default();
        assert_eq!(d.max_worktrees, 5);
        assert!(d.write_roots.is_none());
    }

    #[test]
    fn limits_max_changed_files_default_clamp_and_serde_roundtrip() {
        // 미지정 → 기본 5
        let l = Limits::parse_json(r#"{"maxWorktrees":3}"#).unwrap();
        assert_eq!(l.max_changed_files, 5);
        assert_eq!(Limits::default().max_changed_files, 5);
        // 명시 지정 → 그대로
        let l = Limits::parse_json(r#"{"maxChangedFiles":9}"#).unwrap();
        assert_eq!(l.max_changed_files, 9);
        // 0·음수 → 1로 클램프
        assert_eq!(Limits::parse_json(r#"{"maxChangedFiles":0}"#).unwrap().max_changed_files, 1);
        assert_eq!(
            Limits::parse_json(r#"{"maxChangedFiles":-3}"#).unwrap().max_changed_files,
            1
        );
        // serde 필드 계약 — 카멜케이스 rename + 스네이크케이스 alias + 구조체 기본값 폴백
        let from_serde: Limits = serde_json::from_str(r#"{"maxWorktrees":2,"maxChangedFiles":7}"#).unwrap();
        assert_eq!(from_serde.max_worktrees, 2);
        assert_eq!(from_serde.max_changed_files, 7);
        assert_eq!(from_serde.write_roots, None);
        let alias: Limits = serde_json::from_str(r#"{"max_changed_files":3,"write_roots":["."]}"#).unwrap();
        assert_eq!(alias.max_changed_files, 3);
        assert_eq!(alias.write_roots.as_deref(), Some(&[".".to_string()][..]));
        let bare: Limits = serde_json::from_str("{}").unwrap();
        assert_eq!(bare.max_changed_files, 5);
        assert_eq!(bare.max_worktrees, 5);
        // 직렬화 왕복 — 카멜케이스 키로 나간다
        let out = serde_json::to_string(&Limits::default()).unwrap();
        assert!(out.contains("\"maxChangedFiles\":5"), "{out}");
    }

    #[test]
    fn repo_root_lookup_and_file() {
        let dir = std::env::temp_dir().join(format!("dg-limits-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub/deep")).unwrap();
        std::fs::create_dir_all(dir.join(".herdr")).unwrap();
        std::fs::write(dir.join(".herdr/limits.json"), r#"{"maxWorktrees":2}"#).unwrap();
        let rl = load_for_cwd(&dir.join("sub/deep"), None);
        assert_eq!(rl.repo_root, std::fs::canonicalize(&dir).unwrap());
        assert!(rl.from_file);
        assert_eq!(rl.limits.max_worktrees, 2);
        assert_eq!(
            load_for_cwd(&dir.join("sub/deep"), Some("9"))
                .limits
                .max_worktrees,
            9
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn worktree_add_detection() {
        assert!(is_worktree_add_command("git worktree add ../x.wt -b feat"));
        assert!(is_worktree_add_command(
            "cd repo && git -C repo worktree add /tmp/y main"
        ));
        assert!(is_worktree_add_command("git worktree    add"));
        assert!(!is_worktree_add_command("git worktree list"));
        assert!(!is_worktree_add_command("git worktree remove ../x.wt"));
        assert!(!is_worktree_add_command("echo 'git worktree add'"));
    }

    #[test]
    fn shell_tokens_handle_quotes_and_separators() {
        assert_eq!(
            shell_tokens("a 'b c' \"d\" && e | f"),
            vec!["a", "b c", "d", "e", "f"]
        );
        assert_eq!(
            shell_tokens("grep -n x\\ y file"),
            vec!["grep", "-n", "x y", "file"]
        );
    }

    #[cfg(unix)]  // 절대경로 가정("/Users/x/…") — Windows는 드라이브 접두가 필요해 판정이 달라진다
    #[test]
    fn write_targets_outside_roots() {
        let repo = Path::new("/Users/x/sample");
        let roots = resolve_write_roots(repo, &[".".to_string()]);
        assert!(roots.contains(&PathBuf::from("/Users/x/sample")));
        assert!(roots.contains(&PathBuf::from("/tmp")));
        let cwd = repo.join("sub");
        // 바깥 쓰기
        assert_eq!(
            writes_outside_roots("echo hi > ~/other/notes.md", &cwd, &roots),
            vec!["~/other/notes.md"]
        );
        assert_eq!(
            writes_outside_roots("cat a > /Users/x/other/a.txt", &cwd, &roots),
            vec!["/Users/x/other/a.txt"]
        );
        assert_eq!(
            writes_outside_roots("rm -rf ../../elsewhere", &cwd, &roots),
            vec!["../../elsewhere"]
        );
        assert_eq!(
            writes_outside_roots("cp a.txt /Users/x/other/b.txt", &cwd, &roots),
            vec!["/Users/x/other/b.txt"]
        );
        assert_eq!(
            writes_outside_roots("sed -i '' 's/a/b/' /Users/x/other/f.c", &cwd, &roots),
            vec!["/Users/x/other/f.c"]
        );
        assert_eq!(
            writes_outside_roots("tee /Users/x/other/log", &cwd, &roots),
            vec!["/Users/x/other/log"]
        );
        // 안쪽·보류
        assert!(
            writes_outside_roots("echo hi > out.txt", &cwd, &roots).is_empty(),
            "저장소 안 상대경로"
        );
        assert!(
            writes_outside_roots("echo hi > ../up.txt", &cwd, &roots).is_empty(),
            "cwd/../up.txt = 저장소 안"
        );
        assert!(writes_outside_roots("make build > build.log 2>&1", &cwd, &roots).is_empty());
        assert!(
            writes_outside_roots("echo x > $OUT_DIR/file", &cwd, &roots).is_empty(),
            "환경변수는 보류"
        );
        assert!(writes_outside_roots("echo x > /dev/null", &cwd, &roots).is_empty());
        assert!(writes_outside_roots("rm -rf ./build", &cwd, &roots).is_empty());
        assert!(
            writes_outside_roots("tee /tmp/scratch.log", &cwd, &roots).is_empty(),
            "/tmp는 항상 허용"
        );
    }
}
