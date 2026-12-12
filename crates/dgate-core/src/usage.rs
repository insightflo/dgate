//! 워커 CLI(pi·devin·agy·claude·codex)의 토큰 사용량 수집과 단가표 기반 비용 추정.
//!
//! `dg wrap`이 자식 종료 뒤 호출한다. 각 CLI의 로컬 세션 기록에서 창 안(`[started, ended]`)
//! 호출의 토큰 사용량을 읽기 전용으로 합산하고 단가표가 있으면 비용을 추정한다.
//! 단가표(`~/.config/herdr-quad/pricing.json`, env `DGATE_PRICING_FILE`)가 없으면 토큰만
//! 기록하고 비용은 비워 둔다(`cost_status=estimated`, `cost_usd=NULL`).
//!
//! 수집 원천(모두 종료 뒤 읽기 전용 조회, 외부 프로세스 없음):
//! - pi: `<agentDir>/sessions/-<cwd를 '-'로>-/<ts>_<id>.jsonl`의 `message.role=assistant`
//!   `usage{input,output,cacheRead,cacheWrite}` — `message.timestamp`(epoch ms)로 창 필터.
//! - devin: `~/.local/share/devin/cli/sessions.db` — 같은 cwd·기동 시각의 세션을 골라
//!   `message_nodes.chat_message.metadata.metrics`를 합산. `input_tokens`는 캐시 읽기 제외
//!   (실측: input + cache_read = context_input).
//! - agy: `~/.gemini/antigravity-cli/conversation_summaries.db`의 `workspace_uris`로 대화
//!   id를 찾고 `brain/<id>/.system_generated/logs/transcript.jsonl`의 `PLANNER_RESPONSE`를
//!   `created_at`(ISO)으로 걸러 합산.
//! - claude: `~/.claude/projects/<cwd-slug>/*.jsonl`의 `type=assistant` `message.usage` —
//!   `message.id` 기준 스트리밍 청크 중복 제거 후 최종 토큰 합산.
//! - codex: `~/.codex/sessions/YYYY/MM/DD/rollout-*.jsonl`의 `session_meta.cwd` 일치 파일에서
//!   `event_msg/token_count` `last_token_usage`를 `total_token_usage` 변화 기준으로 중복 제거 합산.
//!
//! 주의: 창 판정은 같은 호스트 시계를 가정한다. 창 밖 메시지(이어가기 세션의 과거분)는
//! 세지 않으므로 under-count가 날 수 있고, 같은 cwd에서 워커가 동시에 돌면 합산될 수 있다.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::Value;

/// 사용량을 수집할 워커 CLI 종류 — `dg wrap`의 자식 argv[0]에서 판별.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsageCli {
    Pi,
    Devin,
    Agy,
    Claude,
    Codex,
}

impl UsageCli {
    pub fn parse(v: &str) -> Option<Self> {
        match v.trim().to_ascii_lowercase().as_str() {
            "pi" => Some(UsageCli::Pi),
            "devin" => Some(UsageCli::Devin),
            "agy" | "antigravity" => Some(UsageCli::Agy),
            "claude" | "claude-code" => Some(UsageCli::Claude),
            "codex" => Some(UsageCli::Codex),
            _ => None,
        }
    }

    /// argv[0] 경로의 마지막 이름으로 판별한다.
    pub fn detect(command0: &str) -> Option<Self> {
        let base = Path::new(command0).file_name()?.to_str()?;
        Self::parse(base)
    }

    /// 전체 argv에서 워커 CLI를 자동 판별한다.
    /// 직접 실행(`pi ...`, `/path/to/devin ...`)뿐 아니라 `sh -c`/`bash -c`/`zsh -c`/
    /// `cmd /C`로 감싼 래핑 명령 안의 선행 `VAR=val`·`exec`·`env`·`cd ... &&` 뒤 실제
    /// 워커 바이너리까지 추출한다.
    pub fn detect_command(argv: &[String]) -> Option<Self> {
        let first = argv.first()?;
        if let Some(cli) = Self::detect(first) {
            return Some(cli);
        }
        let shell_base = Path::new(first)
            .file_name()
            .and_then(|s| s.to_str())
            .map(|s| s.trim_end_matches(".exe").to_ascii_lowercase())?;
        if !matches!(shell_base.as_str(), "sh" | "bash" | "zsh" | "dash" | "cmd") {
            return None;
        }
        let script = argv
            .iter()
            .skip(1)
            .position(|a| matches!(a.to_ascii_lowercase().as_str(), "-c" | "-lc" | "/c"))
            .and_then(|idx| argv.get(idx + 2))?;
        detect_cli_in_shell_script(script)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            UsageCli::Pi => "pi",
            UsageCli::Devin => "devin",
            UsageCli::Agy => "agy",
            UsageCli::Claude => "claude",
            UsageCli::Codex => "codex",
        }
    }
}

/// 셸 `-c` 문자열에서 실제 실행되는 워커 CLI(`pi`·`devin`·`agy`)를 보수적으로 추출한다.
/// 파이프·체인(`&&`, `;`, `||`, `|`)으로 구분된 각 구문의 첫 명령 토큰을 검사한다.
fn detect_cli_in_shell_script(script: &str) -> Option<UsageCli> {
    for segment in script.split([';', '\n', '|']) {
        for sub in segment.split("&&") {
            let mut tokens = sub.split_whitespace();
            while let Some(raw) = tokens.next() {
                let tok = raw.trim_matches(|c| c == '"' || c == '\'');
                if tok.is_empty() {
                    continue;
                }
                // 앞의 `FOO=bar` 환경변수 대입·`exec`·`env`·`nohup` 건너뛰기
                if matches!(tok, "exec" | "env" | "command" | "nohup" | "time") {
                    continue;
                }
                if tok.contains('=') && !tok.starts_with('/') && !tok.starts_with('.') {
                    continue;
                }
                if let Some(cli) = UsageCli::detect(tok) {
                    return Some(cli);
                }
                break; // 이 구문의 첫 실행 명령이 다른 도구면 다음 체인 구문으로
            }
        }
    }
    None
}

/// 합산된 사용량 1건 — 창 안 호출 수(`calls`)와 마지막 호출의 모델 id를 함께 둔다.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageTotals {
    pub cli: Option<UsageCli>,
    pub calls: usize,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    /// `provider/model` 원문 — 단가표 조회에 쓴다
    pub model: Option<String>,
    /// 원천이 금액을 직접 보고한 경우(pi `cost.totalFromProvider`)
    pub reported_usd: Option<f64>,
}

impl UsageTotals {
    fn is_empty(&self) -> bool {
        self.calls == 0
            && self.input_tokens == 0
            && self.output_tokens == 0
            && self.cache_read_tokens == 0
            && self.cache_write_tokens == 0
    }
}

/// 수집 창 — `[started_ms, ended_ms]` (epoch ms). 종료 직후 비동기 기록 여유.
pub struct UsageWindow<'a> {
    pub cli: UsageCli,
    pub cwd: &'a Path,
    pub started_ms: i64,
    pub ended_ms: i64,
}

/// 원천 루트 — 기본값은 홈 기반, 테스트는 임시 디렉터리를 넣는다.
#[derive(Debug, Clone, Default)]
pub struct UsageRoots {
    pub pi_sessions: Option<PathBuf>,
    pub devin_root: Option<PathBuf>,
    pub agy_root: Option<PathBuf>,
    pub claude_projects: Option<PathBuf>,
    pub codex_sessions: Option<PathBuf>,
}

const END_SLACK_MS: i64 = 5_000;
const START_SLACK_MS: i64 = 2_000;

impl UsageRoots {
    fn home() -> Option<PathBuf> {
        dirs::home_dir()
    }
    fn pi_sessions(&self) -> Option<PathBuf> {
        if let Some(p) = &self.pi_sessions {
            return Some(p.clone());
        }
        std::env::var("PI_CODING_AGENT_DIR")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|d| PathBuf::from(d).join("sessions"))
            .or_else(|| Self::home().map(|h| h.join(".pi/agent/sessions")))
    }
    fn devin_root(&self) -> Option<PathBuf> {
        self.devin_root
            .clone()
            .or_else(|| Self::home().map(|h| h.join(".local/share/devin/cli")))
    }
    fn agy_root(&self) -> Option<PathBuf> {
        self.agy_root
            .clone()
            .or_else(|| Self::home().map(|h| h.join(".gemini/antigravity-cli")))
    }
    fn claude_projects(&self) -> Option<PathBuf> {
        self.claude_projects
            .clone()
            .or_else(|| Self::home().map(|h| h.join(".claude/projects")))
    }
    fn codex_sessions(&self) -> Option<PathBuf> {
        if let Some(p) = &self.codex_sessions {
            return Some(p.clone());
        }
        std::env::var("CODEX_HOME")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(|d| PathBuf::from(d).join("sessions"))
            .or_else(|| Self::home().map(|h| h.join(".codex/sessions")))
    }
}

/// `dg wrap` 종료 시 진입점. 원천을 못 찾거나 창 안 기록이 없으면 `None`(unknown 유지).
pub fn collect_usage(win: &UsageWindow<'_>) -> Option<UsageTotals> {
    collect_usage_with_roots(win, &UsageRoots::default())
}

pub fn collect_usage_with_roots(win: &UsageWindow<'_>, roots: &UsageRoots) -> Option<UsageTotals> {
    let t = match win.cli {
        UsageCli::Pi => collect_pi(win, roots.pi_sessions()?.as_path()),
        UsageCli::Devin => collect_devin(win, roots.devin_root()?.as_path()),
        UsageCli::Agy => collect_agy(win, roots.agy_root()?.as_path()),
        UsageCli::Claude => collect_claude(win, roots.claude_projects()?.as_path()),
        UsageCli::Codex => collect_codex(win, roots.codex_sessions()?.as_path()),
    }?;
    if t.is_empty() {
        None
    } else {
        Some(t)
    }
}

// ---------- ISO-8601 → epoch ms (UTC, 소수 초·Z·±HH:MM) ----------

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn iso_to_epoch_ms(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b' ') {
        return None;
    }
    let num = |a: usize, z: usize| String::from_utf8_lossy(&b[a..z]).parse::<i64>().ok();
    let (y, mo, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (h, mi, sec) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let mut ms = days_from_civil(y, mo, d) * 86_400_000 + h * 3_600_000 + mi * 60_000 + sec * 1_000;
    let mut i = 19;
    if i < b.len() && b[i] == b'.' {
        let start = i + 1;
        let mut end = start;
        while end < b.len() && b[end].is_ascii_digit() {
            end += 1;
        }
        let frac = String::from_utf8_lossy(&b[start..end]).to_string();
        let frac = format!("{:0<3}", &frac[..frac.len().min(3)]);
        ms += frac.parse::<i64>().ok()?;
        i = end;
    }
    if i < b.len() && b[i] != b'Z' && b[i] != b'z' {
        let sign = match b[i] {
            b'+' => -1,
            b'-' => 1,
            _ => return None,
        };
        if i + 6 <= b.len() && b[i + 3] == b':' {
            let oh = num(i + 1, i + 3)?;
            let om = num(i + 4, i + 6)?;
            ms += sign * (oh * 3_600_000 + om * 60_000);
        }
    }
    Some(ms)
}

// ---------- pi ----------

/// pi 세션 디렉터리 이름 — 선행 `/`를 떼고 `/`,`\`,`:`를 `-`로, 앞뒤 `--`
/// (session-manager `getDefaultSessionDirPath`와 동일 규칙).
pub fn pi_session_dir_name(cwd: &Path) -> String {
    let s = cwd.display().to_string();
    let s = s.strip_prefix(['/', '\\']).unwrap_or(&s);
    format!("--{}--", s.replace(['/', '\\', ':'], "-"))
}

fn collect_pi(win: &UsageWindow<'_>, sessions_root: &Path) -> Option<UsageTotals> {
    let dir = sessions_root.join(pi_session_dir_name(win.cwd));
    let mut candidates: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    for entry in std::fs::read_dir(&dir).ok()? {
        let Ok(e) = entry else { continue };
        let p = e.path();
        if p.extension().and_then(|x| x.to_str()) != Some("jsonl") {
            continue;
        }
        let Ok(md) = e.metadata() else { continue };
        let modified = md.modified().ok()?;
        let modified_ms = modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_millis() as i64;
        if modified_ms + 1_000 >= win.started_ms {
            candidates.push((modified, p));
        }
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    // 창 시작 뒤에 수정된 세션이 하나도 없으면 종료(이어가기 세션의 과거분을 세지 않는다)
    let (_, path) = candidates.into_iter().next()?;

    let text = std::fs::read_to_string(&path).ok()?;
    let mut t = UsageTotals {
        cli: Some(UsageCli::Pi),
        ..Default::default()
    };
    let lo = win.started_ms - START_SLACK_MS;
    let hi = win.ended_ms + END_SLACK_MS;
    let mut reported = 0.0;
    for line in text.lines() {
        let Ok(v) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let Some(msg) = v.get("message") else {
            continue;
        };
        if msg.get("role").and_then(Value::as_str) != Some("assistant") {
            continue;
        }
        let ts = msg.get("timestamp").and_then(Value::as_i64).or_else(|| {
            v.get("timestamp")
                .and_then(Value::as_str)
                .and_then(iso_to_epoch_ms)
        });
        let Some(ts) = ts else { continue };
        if ts < lo || ts > hi {
            continue;
        }
        let Some(usage) = msg.get("usage") else {
            continue;
        };
        t.calls += 1;
        t.input_tokens += usage.get("input").and_then(Value::as_i64).unwrap_or(0);
        t.output_tokens += usage.get("output").and_then(Value::as_i64).unwrap_or(0);
        t.cache_read_tokens += usage.get("cacheRead").and_then(Value::as_i64).unwrap_or(0);
        t.cache_write_tokens += usage.get("cacheWrite").and_then(Value::as_i64).unwrap_or(0);
        if let (Some(p), Some(m)) = (
            msg.get("provider").and_then(Value::as_str),
            msg.get("model").and_then(Value::as_str),
        ) {
            t.model = Some(format!("{p}/{m}"));
        }
        if let Some(cost) = usage.get("cost") {
            if cost.get("totalFromProvider").and_then(Value::as_bool) == Some(true) {
                reported += cost.get("total").and_then(Value::as_f64).unwrap_or(0.0);
            }
        }
    }
    if reported > 0.0 {
        t.reported_usd = Some(reported);
    }
    Some(t)
}

// ---------- devin ----------

fn collect_devin(win: &UsageWindow<'_>, root: &Path) -> Option<UsageTotals> {
    let db_path = root.join("sessions.db");
    if !db_path.exists() {
        return None;
    }
    let conn = rusqlite::Connection::open_with_flags(
        &db_path,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let cwd_s = win.cwd.display().to_string();
    let started_s = (win.started_ms - START_SLACK_MS).div_euclid(1_000);
    let ended_s = (win.ended_ms + END_SLACK_MS).div_euclid(1_000);
    // 기동 시각 이후에 같은 cwd에서 만들어진 세션 중 가장 최근 것 — pid 락은 stale이 많아 쓰지 않는다
    let (session_id, model): (String, Option<String>) = conn
        .query_row(
            "SELECT id, model FROM sessions WHERE working_directory = ?1 \
             AND created_at >= ?2 AND created_at <= ?3 ORDER BY created_at DESC, last_activity_at DESC LIMIT 1",
            rusqlite::params![cwd_s, started_s, ended_s],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    let (inp, out, cr, cw, calls): (Option<i64>, Option<i64>, Option<i64>, Option<i64>, i64) = conn
        .query_row(
            "SELECT SUM(json_extract(chat_message,'$.metadata.metrics.input_tokens')), \
                    SUM(json_extract(chat_message,'$.metadata.metrics.output_tokens')), \
                    SUM(json_extract(chat_message,'$.metadata.metrics.cache_read_tokens')), \
                    SUM(json_extract(chat_message,'$.metadata.metrics.cache_creation_tokens')), \
                    COUNT(*) \
             FROM message_nodes WHERE session_id = ?1 \
               AND json_extract(chat_message,'$.role') = 'assistant' \
               AND json_extract(chat_message,'$.metadata.metrics.input_tokens') IS NOT NULL",
            rusqlite::params![session_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .ok()?;
    Some(UsageTotals {
        cli: Some(UsageCli::Devin),
        calls: calls as usize,
        input_tokens: inp.unwrap_or(0),
        output_tokens: out.unwrap_or(0),
        cache_read_tokens: cr.unwrap_or(0),
        cache_write_tokens: cw.unwrap_or(0),
        model,
        reported_usd: None,
    })
}

// ---------- agy ----------

fn collect_agy(win: &UsageWindow<'_>, root: &Path) -> Option<UsageTotals> {
    let summaries = root.join("conversation_summaries.db");
    if !summaries.exists() {
        return None;
    }
    let conn = rusqlite::Connection::open_with_flags(
        &summaries,
        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let uri = format!(
        "file://{}",
        win.cwd.display().to_string().trim_end_matches('/')
    );
    let mut stmt = conn
        .prepare("SELECT conversation_id FROM conversation_summaries WHERE workspace_uris LIKE ?1")
        .ok()?;
    let rows = stmt
        .query_map(rusqlite::params![format!("%{uri}%")], |r| {
            r.get::<_, String>(0)
        })
        .ok()?;
    let ids: Vec<String> = rows.filter_map(Result::ok).collect();
    let mut t = UsageTotals {
        cli: Some(UsageCli::Agy),
        ..Default::default()
    };
    let lo = win.started_ms - START_SLACK_MS;
    let hi = win.ended_ms + END_SLACK_MS;
    let mut newest_model: Option<(i64, String)> = None;
    for id in &ids {
        let path = root.join(format!(
            "brain/{id}/.system_generated/logs/transcript.jsonl"
        ));
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if v.get("type").and_then(Value::as_str) != Some("PLANNER_RESPONSE") {
                continue;
            }
            let Some(ts) = v
                .get("created_at")
                .and_then(Value::as_str)
                .and_then(iso_to_epoch_ms)
            else {
                continue;
            };
            if ts < lo || ts > hi {
                continue;
            }
            t.calls += 1;
            t.input_tokens += v.get("input_tokens").and_then(Value::as_i64).unwrap_or(0);
            t.output_tokens += v.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
            t.cache_read_tokens += v
                .get("cache_read_tokens")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if let Some(m) = v.get("model").and_then(Value::as_str) {
                if newest_model.as_ref().map(|(n, _)| ts >= *n).unwrap_or(true) {
                    newest_model = Some((ts, m.to_string()));
                }
            }
        }
    }
    t.model = newest_model.map(|(_, m)| m);
    Some(t)
}

// ---------- claude ----------

fn claude_project_slug_from_str(s: &str) -> String {
    let trimmed = s.strip_prefix(r"\\?\").unwrap_or(s);
    trimmed.replace(['/', '\\', '.', ':'], "-")
}

fn claude_project_slug(cwd: &Path) -> String {
    let resolved = std::fs::canonicalize(cwd).unwrap_or_else(|_| cwd.to_path_buf());
    claude_project_slug_from_str(&resolved.to_string_lossy())
}

fn file_mtime_ms(path: &Path) -> Option<i64> {
    let mt = std::fs::metadata(path).ok()?.modified().ok()?;
    mt.duration_since(std::time::UNIX_EPOCH)
        .ok()
        .map(|d| d.as_millis() as i64)
}

fn collect_claude(win: &UsageWindow<'_>, projects_root: &Path) -> Option<UsageTotals> {
    let slug = claude_project_slug(win.cwd);
    let mut dir = projects_root.join(&slug);
    if !dir.is_dir() {
        let raw_slug = claude_project_slug_from_str(&win.cwd.to_string_lossy());
        dir = projects_root.join(raw_slug);
        if !dir.is_dir() {
            return None;
        }
    }
    let lo = win.started_ms - START_SLACK_MS;
    let hi = win.ended_ms + END_SLACK_MS;
    // Claude Code는 동일 message.id에 대해 스트리밍 중간 청크를 여러 줄 남길 수 있어
    // message.id(없으면 requestId, 둘 다 없으면 고유 순번)별 마지막 스냅숏만 합산한다.
    let mut per_msg: BTreeMap<String, (i64, i64, i64, i64, i64, Option<String>)> = BTreeMap::new();
    let mut anon_seq: usize = 0;

    let entries = std::fs::read_dir(&dir).ok()?;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("jsonl") {
            continue;
        }
        if let Some(mt) = file_mtime_ms(&path) {
            if mt < lo - 60_000 {
                continue;
            }
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in text.lines() {
            if !line.contains("\"usage\"") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            if v.get("type").and_then(Value::as_str) != Some("assistant") {
                continue;
            }
            let Some(ts) = v
                .get("timestamp")
                .and_then(Value::as_str)
                .and_then(iso_to_epoch_ms)
            else {
                continue;
            };
            if ts < lo || ts > hi {
                continue;
            }
            let Some(msg) = v.get("message").and_then(Value::as_object) else {
                continue;
            };
            let model = msg
                .get("model")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|m| !m.is_empty() && *m != "<synthetic>");
            if msg.get("model").and_then(Value::as_str) == Some("<synthetic>") {
                continue;
            }
            let Some(u) = msg.get("usage").and_then(Value::as_object) else {
                continue;
            };
            let inp = u.get("input_tokens").and_then(Value::as_i64).unwrap_or(0);
            let out = u.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
            let cr = u
                .get("cache_read_input_tokens")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            let cw = u
                .get("cache_creation_input_tokens")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            if inp == 0 && out == 0 && cr == 0 && cw == 0 {
                continue;
            }
            let key = msg
                .get("id")
                .and_then(Value::as_str)
                .or_else(|| v.get("requestId").and_then(Value::as_str))
                .map(|s| s.to_string())
                .unwrap_or_else(|| {
                    anon_seq += 1;
                    format!("anon-{anon_seq}")
                });
            per_msg.insert(key, (ts, inp, out, cr, cw, model.map(String::from)));
        }
    }

    let mut t = UsageTotals {
        cli: Some(UsageCli::Claude),
        ..Default::default()
    };
    let mut newest_model: Option<(i64, String)> = None;
    for (ts, inp, out, cr, cw, model) in per_msg.into_values() {
        t.calls += 1;
        t.input_tokens += inp;
        t.output_tokens += out;
        t.cache_read_tokens += cr;
        t.cache_write_tokens += cw;
        if let Some(m) = model {
            if newest_model.as_ref().map(|(n, _)| ts >= *n).unwrap_or(true) {
                newest_model = Some((ts, m));
            }
        }
    }
    t.model = newest_model.map(|(_, m)| m);
    Some(t)
}

// ---------- codex ----------

fn norm_cwd_str(p: &Path) -> String {
    std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .trim_end_matches(['/', '\\'])
        .to_string()
}

fn collect_recent_codex_files(dir: &Path, depth: usize, min_mtime_ms: i64, out: &mut Vec<PathBuf>) {
    if depth > 4 || out.len() >= 128 {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    paths.sort();
    paths.reverse();
    for p in paths {
        if out.len() >= 128 {
            break;
        }
        if p.is_dir() {
            collect_recent_codex_files(&p, depth + 1, min_mtime_ms, out);
        } else if p.extension().and_then(|s| s.to_str()) == Some("jsonl") {
            if file_mtime_ms(&p).map(|mt| mt >= min_mtime_ms).unwrap_or(true) {
                out.push(p);
            }
        }
    }
}

fn collect_codex(win: &UsageWindow<'_>, sessions_root: &Path) -> Option<UsageTotals> {
    if !sessions_root.is_dir() {
        return None;
    }
    let lo = win.started_ms - START_SLACK_MS;
    let hi = win.ended_ms + END_SLACK_MS;
    let target_canon = norm_cwd_str(win.cwd);
    let target_raw = win
        .cwd
        .to_string_lossy()
        .trim_end_matches(['/', '\\'])
        .to_string();

    let mut files = Vec::new();
    collect_recent_codex_files(sessions_root, 0, lo - 60_000, &mut files);

    let mut t = UsageTotals {
        cli: Some(UsageCli::Codex),
        ..Default::default()
    };
    let mut newest_model: Option<(i64, String)> = None;

    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let mut cwd_matched = false;
        let mut session_model: Option<String> = None;
        let mut last_total_sig: Option<(i64, i64, i64)> = None;
        for line in text.lines() {
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            match v.get("type").and_then(Value::as_str) {
                Some("session_meta") => {
                    if let Some(c) = v.pointer("/payload/cwd").and_then(Value::as_str) {
                        let norm = norm_cwd_str(Path::new(c));
                        let raw = c.trim_end_matches(['/', '\\']);
                        if norm == target_canon || raw == target_raw {
                            cwd_matched = true;
                        } else {
                            break; // 다른 저장소 세션 — 즉시 건너뜀
                        }
                    }
                }
                Some("turn_context") => {
                    if !cwd_matched {
                        continue;
                    }
                    if let Some(m) = v.pointer("/payload/model").and_then(Value::as_str) {
                        if !m.trim().is_empty() {
                            session_model = Some(m.trim().to_string());
                        }
                    }
                }
                Some("event_msg") => {
                    if !cwd_matched {
                        continue;
                    }
                    if v.pointer("/payload/type").and_then(Value::as_str) != Some("token_count") {
                        continue;
                    }
                    let Some(info) = v.pointer("/payload/info").and_then(Value::as_object) else {
                        continue;
                    };
                    let Some(ts) = v
                        .get("timestamp")
                        .and_then(Value::as_str)
                        .and_then(iso_to_epoch_ms)
                    else {
                        continue;
                    };
                    // total_token_usage가 그대로인 중복 스냅숏은 스킵
                    let total_sig = info.get("total_token_usage").and_then(Value::as_object).map(|tu| {
                        (
                            tu.get("total_tokens").and_then(Value::as_i64).unwrap_or(0),
                            tu.get("input_tokens").and_then(Value::as_i64).unwrap_or(0),
                            tu.get("output_tokens").and_then(Value::as_i64).unwrap_or(0),
                        )
                    });
                    if total_sig.is_some() && total_sig == last_total_sig {
                        continue;
                    }
                    last_total_sig = total_sig;
                    if ts < lo || ts > hi {
                        continue;
                    }
                    let Some(lu) = info.get("last_token_usage").and_then(Value::as_object) else {
                        continue;
                    };
                    let raw_in = lu.get("input_tokens").and_then(Value::as_i64).unwrap_or(0);
                    let cached = lu
                        .get("cached_input_tokens")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let cw = lu
                        .get("cache_write_input_tokens")
                        .and_then(Value::as_i64)
                        .unwrap_or(0);
                    let out = lu.get("output_tokens").and_then(Value::as_i64).unwrap_or(0);
                    // Codex(OpenAI) input_tokens는 cached_input_tokens를 포함하므로 미캐시 입력만 분리
                    let uncached_in = (raw_in - cached).max(0);
                    t.calls += 1;
                    t.input_tokens += uncached_in;
                    t.output_tokens += out;
                    t.cache_read_tokens += cached;
                    t.cache_write_tokens += cw;
                    if let Some(m) = &session_model {
                        if newest_model.as_ref().map(|(n, _)| ts >= *n).unwrap_or(true) {
                            newest_model = Some((ts, m.clone()));
                        }
                    }
                }
                _ => {}
            }
        }
    }
    t.model = newest_model.map(|(_, m)| m);
    Some(t)
}

// ---------- 단가표 ----------

/// 모델 1건 단가 — 1M 토큰당 USD. 비어 있는 칸은 0달러로 계산하지 않고 그 모델을
/// 단가 미상으로 본다(`None`).
#[derive(Debug, Clone, Copy, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct ModelPrice {
    #[serde(default, alias = "inputPer1m")]
    pub input: Option<f64>,
    #[serde(default, alias = "outputPer1m")]
    pub output: Option<f64>,
    #[serde(default, alias = "cacheReadPer1m")]
    pub cache_read: Option<f64>,
    #[serde(default, alias = "cacheWritePer1m")]
    pub cache_write: Option<f64>,
}

/// `pricing.json` — `{"currency":"USD","models":{"<model>":{input,output,cache_read,cache_write}}}`.
/// 키는 모델 id 전체(`zai/glm-5.3`) 또는 `/` 뒤 이름(`glm-5.3`)이고, 사고 강도 접미사
/// (`-high`·`-medium`·`-low`·`-max`·`--fast`)는 떼고 조회한다.
#[derive(Debug, Clone, Default, PartialEq, serde::Deserialize, serde::Serialize)]
pub struct PricingTable {
    #[serde(default)]
    pub currency: Option<String>,
    #[serde(default)]
    pub models: BTreeMap<String, ModelPrice>,
}

const LEVEL_SUFFIXES: [&str; 6] = ["-high", "-medium", "-low", "-max", "-minimal", "--fast"];

impl PricingTable {
    pub fn default_path() -> Option<PathBuf> {
        if let Some(p) = std::env::var("DGATE_PRICING_FILE")
            .ok()
            .filter(|s| !s.trim().is_empty())
        {
            return Some(PathBuf::from(p));
        }
        dirs::home_dir().map(|h| h.join(".config/herdr-quad/pricing.json"))
    }

    pub fn load_from(path: &Path) -> Option<PricingTable> {
        let text = std::fs::read_to_string(path).ok()?;
        serde_json::from_str(&text).ok()
    }

    pub fn load_default() -> Option<(PathBuf, PricingTable)> {
        let p = Self::default_path()?;
        let t = Self::load_from(&p)?;
        Some((p, t))
    }

    /// 모델 id → 단가. `provider/vendor/model-pro`는 전체 → `vendor/model-pro` →
    /// `glm-5.4` 순으로, 각각 강도 접미사를 뗀 이름으로도 찾는다.
    pub fn lookup(&self, model: &str) -> Option<ModelPrice> {
        let m = model.trim().to_ascii_lowercase();
        let stripped = |s: &str| -> String {
            for suf in LEVEL_SUFFIXES {
                if let Some(x) = s.strip_suffix(suf) {
                    return x.to_string();
                }
            }
            s.to_string()
        };
        let mut candidates: Vec<String> = vec![m.clone(), stripped(&m)];
        let parts: Vec<&str> = m.split('/').collect();
        for i in 1..parts.len() {
            let suffix = parts[i..].join("/");
            candidates.push(suffix.clone());
            candidates.push(stripped(&suffix));
        }
        for c in candidates {
            if let Some(p) = self.models.get(&c) {
                return Some(*p);
            }
        }
        None
    }

    /// 토큰 합계 → USD. 입력·출력 단가가 없으면 `None`(금액 추정 불가).
    pub fn estimate_usd(&self, t: &UsageTotals) -> Option<f64> {
        let model = t.model.as_deref()?;
        let p = self.lookup(model)?;
        let per = |tokens: i64, price: Option<f64>| -> Option<f64> {
            if tokens <= 0 {
                return Some(0.0);
            }
            price.map(|u| tokens as f64 * u / 1_000_000.0)
        };
        let usd = per(t.input_tokens, p.input)?
            + per(t.output_tokens, p.output)?
            + per(t.cache_read_tokens, p.cache_read)?
            + per(t.cache_write_tokens, p.cache_write)?;
        Some((usd * 1e8).round() / 1e8)
    }
}

/// 수집 결과를 `decision_events` 칸으로 옮긴 값.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct UsageRecord {
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub cost_usd: Option<f64>,
    /// `reported` | `estimated` — 원천 금액이 있으면 reported, 단가 적용이면 estimated,
    /// 토큰은 있지만 단가가 없으면 estimated(cost_usd=None)
    pub cost_status: &'static str,
    pub cli: Option<&'static str>,
    pub model: Option<String>,
    pub calls: usize,
    /// 단가표 경로 — 없었으면 None
    pub pricing_file: Option<PathBuf>,
}

pub fn to_record(t: &UsageTotals, pricing: Option<&(PathBuf, PricingTable)>) -> UsageRecord {
    let (cost_usd, status) = if let Some(r) = t.reported_usd {
        (Some(r), "reported")
    } else if let Some((_, table)) = pricing {
        match table.estimate_usd(t) {
            Some(u) => (Some(u), "estimated"),
            None => (None, "estimated"),
        }
    } else {
        (None, "estimated")
    };
    UsageRecord {
        input_tokens: t.input_tokens,
        output_tokens: t.output_tokens,
        cache_read_tokens: t.cache_read_tokens,
        cache_write_tokens: t.cache_write_tokens,
        cost_usd,
        cost_status: status,
        cli: t.cli.map(|c| c.as_str()),
        model: t.model.clone(),
        calls: t.calls,
        pricing_file: pricing.map(|(p, _)| p.clone()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(p: &Path, s: &str) {
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, s).unwrap();
    }

    /// 테스트 끝나면 지우는 임시 홈 — 발자국(footprint) 스캔에 테스트 DB가 남지 않게 한다.
    struct TmpHome(PathBuf);
    impl Drop for TmpHome {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    impl std::ops::Deref for TmpHome {
        type Target = PathBuf;
        fn deref(&self) -> &PathBuf {
            &self.0
        }
    }

    fn tmp(name: &str) -> TmpHome {
        let d = std::env::temp_dir().join(format!("dg-usage-test-{}-{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        TmpHome(d)
    }

    #[test]
    fn iso_parsing_covers_fraction_and_offset() {
        assert_eq!(iso_to_epoch_ms("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(
            iso_to_epoch_ms("2026-12-01T06:24:56Z"),
            Some(1_796_106_296_000)
        );
        assert_eq!(
            iso_to_epoch_ms("2026-11-29T20-27-01.346Z"),
            Some(1_795_984_021_346)
        );
        assert_eq!(
            iso_to_epoch_ms("2026-12-01T09:00:00+09:00"),
            iso_to_epoch_ms("2026-12-01T00:00:00Z")
        );
        assert_eq!(iso_to_epoch_ms("garbage"), None);
    }

    #[test]
    fn detect_cli_from_argv0_only() {
        assert_eq!(UsageCli::detect("/usr/local/bin/pi"), Some(UsageCli::Pi));
        assert_eq!(UsageCli::detect("devin"), Some(UsageCli::Devin));
        assert_eq!(UsageCli::detect("agy"), Some(UsageCli::Agy));
        assert_eq!(
            UsageCli::detect("bash"),
            None,
            "`bash -c`는 자동 판별 대상 아님"
        );
        assert_eq!(UsageCli::parse("antigravity"), Some(UsageCli::Agy));
    }

    #[test]
    fn pi_session_dir_name_matches_real_layout() {
        assert_eq!(
            pi_session_dir_name(Path::new("/Users/x/proj")),
            "--Users-x-proj--"
        );
        assert_eq!(pi_session_dir_name(Path::new("/a/b/c")), "--a-b-c--");
    }

    #[test]
    fn pi_sums_assistant_usage_inside_window_only() {
        let _home = tmp("pi"); let home = &_home;
        let cwd = Path::new("/sample/proj");
        let sessions = home.join("sessions").join(pi_session_dir_name(cwd));
        // 창: 1000..5000. 세션 헤더와 두 assistant(창 안 1, 창 밖 1), user 1, toolResult 1
        let line = |ts: i64, role: &str, input: i64, provider: &str, model: &str| {
            format!(
                r#"{{"type":"message","timestamp":"x","message":{{"role":"{role}","timestamp":{ts},"provider":"{provider}","model":"{model}","usage":{{"input":{input},"output":10,"cacheRead":2,"cacheWrite":1,"cost":{{"total":0,"totalFromProvider":false}}}}}}}}"#
            )
        };
        let body = vec![
            r#"{"type":"session","version":3,"id":"s1","cwd":"/sample/proj"}"#.to_string(),
            line(900, "assistant", 111, "zai", "glm-5.3"), // 창 시작 2초 여유 안 → 포함
            line(4_000, "assistant", 500, "zai", "glm-5.3"),
            r#"{"type":"message","message":{"role":"user","timestamp":4200}}"#.to_string(),
            line(20_000, "assistant", 999, "zai", "glm-5.3"), // 창 밖 → 제외
        ]
        .join("\n");
        write(&sessions.join("2026-12-01T00-00-00.000Z_s1.jsonl"), &body);
        let roots = UsageRoots {
            pi_sessions: Some(home.join("sessions")),
            ..Default::default()
        };
        let win = UsageWindow {
            cli: UsageCli::Pi,
            cwd,
            started_ms: 1_000,
            ended_ms: 5_000,
        };
        let t = collect_usage_with_roots(&win, &roots).unwrap();
        assert_eq!(t.calls, 2);
        assert_eq!(t.input_tokens, 611);
        assert_eq!(t.output_tokens, 20);
        assert_eq!(t.cache_read_tokens, 4);
        assert_eq!(t.model.as_deref(), Some("zai/glm-5.3"));
        assert!(
            t.reported_usd.is_none(),
            "pi cost.totalFromProvider=false → reported 아님"
        );
    }

    #[test]
    fn pi_file_older_than_window_is_ignored() {
        let _home = tmp("pi-old"); let home = &_home;
        let cwd = Path::new("/sample/old");
        let sessions = home.join("sessions").join(pi_session_dir_name(cwd));
        let old = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(1_000);
        write(
            &sessions.join("old.jsonl"),
            r#"{"type":"message","message":{"role":"assistant","timestamp":1100,"usage":{"input":5}}}"#,
        );
        let p = sessions.join("old.jsonl");
        let f = std::fs::File::options().write(true).open(&p).unwrap();
        f.set_modified(old).unwrap();
        let roots = UsageRoots {
            pi_sessions: Some(home.join("sessions")),
            ..Default::default()
        };
        let win = UsageWindow {
            cli: UsageCli::Pi,
            cwd,
            started_ms: 10_000_000,
            ended_ms: 10_001_000,
        };
        assert!(collect_usage_with_roots(&win, &roots).is_none());
    }

    #[test]
    fn devin_sums_metrics_for_session_created_in_window() {
        let _home = tmp("devin"); let home = &_home;
        let db = home.join("sessions.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE sessions(id TEXT, working_directory TEXT, model TEXT, created_at INTEGER, last_activity_at INTEGER);
             CREATE TABLE message_nodes(session_id TEXT, chat_message TEXT);
             INSERT INTO sessions VALUES('old','/sample/proj','coder-v2-max',0,5);
             INSERT INTO sessions VALUES('new','/sample/proj','coder-v2-max',4,5);
             INSERT INTO message_nodes VALUES('old','{\"role\":\"assistant\",\"metadata\":{\"metrics\":{\"input_tokens\":9999}}}');
             INSERT INTO message_nodes VALUES('new','{\"role\":\"assistant\",\"metadata\":{\"metrics\":{\"input_tokens\":100,\"output_tokens\":7,\"cache_read_tokens\":40,\"cache_creation_tokens\":5}}}');
             INSERT INTO message_nodes VALUES('new','{\"role\":\"assistant\",\"metadata\":{\"metrics\":{\"input_tokens\":10,\"output_tokens\":1}}}');
             INSERT INTO message_nodes VALUES('new','{\"role\":\"user\"}');",
        )
        .unwrap();
        drop(conn);
        let roots = UsageRoots {
            devin_root: Some(home.to_path_buf()),
            ..Default::default()
        };
        let win = UsageWindow {
            cli: UsageCli::Devin,
            cwd: Path::new("/sample/proj"),
            started_ms: 1_000,
            ended_ms: 5_000,
        };
        let t = collect_usage_with_roots(&win, &roots).unwrap();
        assert_eq!(t.calls, 2);
        assert_eq!(t.input_tokens, 110);
        assert_eq!(t.output_tokens, 8);
        assert_eq!(t.cache_read_tokens, 40);
        assert_eq!(t.cache_write_tokens, 5);
        assert_eq!(t.model.as_deref(), Some("coder-v2-max"));
    }

    #[test]
    fn agy_sums_planner_responses_for_workspace_in_window() {
        let _home = tmp("agy"); let home = &_home;
        let db = home.join("conversation_summaries.db");
        let conn = rusqlite::Connection::open(&db).unwrap();
        conn.execute_batch(
            "CREATE TABLE conversation_summaries(conversation_id TEXT, workspace_uris TEXT);
             INSERT INTO conversation_summaries VALUES('c1','[\"file:///sample/proj\"]');
             INSERT INTO conversation_summaries VALUES('c2','[\"file:///other\"]');",
        )
        .unwrap();
        drop(conn);
        // 2026-12-01T06:24:56Z = 1_796_106_296_000 ms ; 창 = 그 시각 -1s ~ +10s
        let rec = |ts: &str, inp: i64| {
            format!(
                r#"{{"type":"PLANNER_RESPONSE","created_at":"{ts}","model":"gemini-4-neon-high","input_tokens":{inp},"cache_read_tokens":3,"output_tokens":2}}"#
            )
        };
        write(
            &home.join("brain/c1/.system_generated/logs/transcript.jsonl"),
            &vec![
                rec("2026-12-01T06:24:50Z", 9999),
                r#"{"type":"USER_INPUT"}"#.to_string(),
                rec("2026-12-01T06:24:56Z", 100),
            ]
            .join("\n"),
        );
        write(
            &home.join("brain/c2/.system_generated/logs/transcript.jsonl"),
            &rec("2026-12-01T06:24:56Z", 7777),
        );
        let roots = UsageRoots {
            agy_root: Some(home.to_path_buf()),
            ..Default::default()
        };
        let win = UsageWindow {
            cli: UsageCli::Agy,
            cwd: Path::new("/sample/proj"),
            started_ms: 1_796_106_295_000,
            ended_ms: 1_796_106_306_000,
        };
        let t = collect_usage_with_roots(&win, &roots).unwrap();
        assert_eq!(t.calls, 1);
        assert_eq!(t.input_tokens, 100);
        assert_eq!(t.model.as_deref(), Some("gemini-4-neon-high"));
    }

    #[test]
    fn pricing_lookup_strips_provider_and_level_and_prices_per_1m() {
        let table: PricingTable = serde_json::from_str(
            r#"{"currency":"USD","models":{"model-pro":{"input":1.0,"output":2.0,"cache_read":0.1,"cache_write":1.0},"coder-v2":{"input":0.5,"output":1.0}}}"#,
        )
        .unwrap();
        assert_eq!(table.lookup("vendor/model-pro").unwrap().input, Some(1.0));
        assert_eq!(
            table
                .lookup("custom-provider/vendor/model-pro-high")
                .unwrap()
                .output,
            Some(2.0)
        );
        assert_eq!(table.lookup("coder-v2-max").unwrap().input, Some(0.5));
        assert!(table.lookup("gpt-6-astra").is_none());
        let mut t = UsageTotals {
            model: Some("custom-provider/vendor/model-pro-high".into()),
            input_tokens: 1_000_000,
            output_tokens: 500_000,
            cache_read_tokens: 2_000_000,
            cache_write_tokens: 0,
            ..Default::default()
        };
        let usd = table.estimate_usd(&t).unwrap();
        assert!((usd - 2.2).abs() < 1e-9, "{usd}");
        // 입력 단가가 없는 모델 → 금액 None(0달러로 위장하지 않음)
        t.model = Some("coder-v2-max".into());
        assert!(
            table.estimate_usd(&t).is_none(),
            "cache_read 단가 없는데 캐시 읽기 토큰이 있으면 미상"
        );
        t.cache_read_tokens = 0;
        assert!((table.estimate_usd(&t).unwrap() - 1.0).abs() < 1e-9);
    }

    #[test]
    fn to_record_status_matrix() {
        let mut t = UsageTotals {
            input_tokens: 10,
            model: Some("zai/glm-5.3".into()),
            ..Default::default()
        };
        let none = to_record(&t, None);
        assert_eq!(none.cost_status, "estimated");
        assert!(none.cost_usd.is_none(), "단가표 없음 → 금액 비움");
        let pricing = (PathBuf::from("/p/pricing.json"), PricingTable::default());
        assert!(to_record(&t, Some(&pricing)).cost_usd.is_none());
        t.reported_usd = Some(0.5);
        assert_eq!(to_record(&t, None).cost_status, "reported");
    }

    #[test]
    fn detect_command_extracts_worker_from_shell_wrappers() {
        let s = |xs: &[&str]| xs.iter().map(|x| x.to_string()).collect::<Vec<_>>();
        assert_eq!(UsageCli::detect_command(&s(&["/Users/u/.bun/bin/pi", "--print"])), Some(UsageCli::Pi));
        assert_eq!(UsageCli::detect_command(&s(&["sh", "-c", "exec pi --print hi"])), Some(UsageCli::Pi));
        assert_eq!(
            UsageCli::detect_command(&s(&["bash", "-lc", "cd /tmp && FOO=1 /opt/bin/devin run"])),
            Some(UsageCli::Devin)
        );
        assert_eq!(
            UsageCli::detect_command(&s(&["cmd.exe", "/C", "agy --help"])),
            Some(UsageCli::Agy)
        );
        assert_eq!(UsageCli::detect_command(&s(&["sh", "-c", "echo hi"])), None);
        assert_eq!(UsageCli::detect_command(&s(&["claude", "-p", "hi"])), Some(UsageCli::Claude));
        assert_eq!(UsageCli::detect_command(&s(&["sh", "-c", "codex exec -s read-only hi"])), Some(UsageCli::Codex));
    }

    #[test]
    fn claude_project_slug_strips_windows_verbatim_and_replaces_colon() {
        assert_eq!(
            claude_project_slug_from_str(r"\\?\C:\Users\runner\AppData\Local\Temp\repo.a"),
            "C--Users-runner-AppData-Local-Temp-repo-a"
        );
        assert_eq!(
            claude_project_slug_from_str("/Users/dev/project.x"),
            "-Users-dev-project-x"
        );
    }

    #[test]
    fn claude_dedups_streaming_chunks_and_skips_synthetic() {
        let t = tmp("claude");
        let cwd = t.0.join("repo-a");
        std::fs::create_dir_all(&cwd).unwrap();
        let slug = claude_project_slug(&cwd);
        let proj = t.0.join("claude_projects").join(&slug);
        std::fs::create_dir_all(&proj).unwrap();

        // 고정 과거 ISO 시각(2025-06-01T12:00:10Z) — 모든 호스트/CI 시계에서 파일 mtime >= lo 보장
        let ts_in = iso_to_epoch_ms("2025-06-01T12:00:10.000Z").unwrap();
        let jsonl = [
            // 스트리밍 중간 청크 (msg_1, output 10)
            r#"{"type":"assistant","timestamp":"2025-06-01T12:00:08.000Z","message":{"id":"msg_1","model":"claude-sonnet-4-5","usage":{"input_tokens":100,"output_tokens":10,"cache_read_input_tokens":500,"cache_creation_input_tokens":50}}}"#,
            // 스트리밍 최종 청크 (msg_1, output 45 → 이전 청크를 덮어써야 함)
            r#"{"type":"assistant","timestamp":"2025-06-01T12:00:10.000Z","message":{"id":"msg_1","model":"claude-sonnet-4-5","usage":{"input_tokens":100,"output_tokens":45,"cache_read_input_tokens":500,"cache_creation_input_tokens":50}}}"#,
            // synthetic 에러 응답 → 무시
            r#"{"type":"assistant","timestamp":"2025-06-01T12:00:11.000Z","message":{"id":"msg_syn","model":"<synthetic>","usage":{"input_tokens":0,"output_tokens":0}}}"#,
            // 창 밖 과거 메시지 → 무시
            r#"{"type":"assistant","timestamp":"2025-06-01T11:00:00.000Z","message":{"id":"msg_old","model":"claude-sonnet-4-5","usage":{"input_tokens":9999,"output_tokens":9999}}}"#,
        ]
        .join("\n");
        std::fs::write(proj.join("sess.jsonl"), jsonl).unwrap();

        let got = collect_usage_with_roots(
            &UsageWindow {
                cli: UsageCli::Claude,
                cwd: &cwd,
                started_ms: ts_in - 5_000,
                ended_ms: ts_in + 5_000,
            },
            &UsageRoots {
                claude_projects: Some(t.0.join("claude_projects")),
                ..Default::default()
            },
        )
        .expect("claude usage collected");
        assert_eq!(got.cli, Some(UsageCli::Claude));
        assert_eq!(got.calls, 1);
        assert_eq!(got.input_tokens, 100);
        assert_eq!(got.output_tokens, 45);
        assert_eq!(got.cache_read_tokens, 500);
        assert_eq!(got.cache_write_tokens, 50);
        assert_eq!(got.model.as_deref(), Some("claude-sonnet-4-5"));
    }

    #[test]
    fn codex_sums_uncached_inputs_and_dedups_total_snapshots() {
        let t = tmp("codex");
        let cwd = t.0.join("repo-b");
        std::fs::create_dir_all(&cwd).unwrap();
        let sess_dir = t.0.join("codex_sessions/2026/12/04");
        std::fs::create_dir_all(&sess_dir).unwrap();

        let ts_in = iso_to_epoch_ms("2025-06-01T12:10:10.000Z").unwrap();
        let cwd_s = cwd.to_string_lossy().replace('\\', "\\\\");
        let jsonl = [
            format!(r#"{{"type":"session_meta","timestamp":"2025-06-01T12:10:00.000Z","payload":{{"cwd":"{cwd_s}"}}}}"#),
            r#"{"type":"turn_context","timestamp":"2025-06-01T12:10:01.000Z","payload":{"model":"gpt-5.3-codex"}}"#.to_string(),
            // 1턴: raw input 1000 중 cached 700 → uncached 300, output 80
            r#"{"type":"event_msg","timestamp":"2025-06-01T12:10:05.000Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1000,"cached_input_tokens":700,"cache_write_input_tokens":0,"output_tokens":80,"total_tokens":1080},"total_token_usage":{"input_tokens":1000,"cached_input_tokens":700,"output_tokens":80,"total_tokens":1080}}}}"#.to_string(),
            // 동일 total_token_usage 중복 스냅숏 → 스킵
            r#"{"type":"event_msg","timestamp":"2025-06-01T12:10:06.000Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1000,"cached_input_tokens":700,"cache_write_input_tokens":0,"output_tokens":80,"total_tokens":1080},"total_token_usage":{"input_tokens":1000,"cached_input_tokens":700,"output_tokens":80,"total_tokens":1080}}}}"#.to_string(),
            // 2턴: raw input 1200 중 cached 1000 → uncached 200, output 120
            r#"{"type":"event_msg","timestamp":"2025-06-01T12:10:12.000Z","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1200,"cached_input_tokens":1000,"cache_write_input_tokens":10,"output_tokens":120,"total_tokens":1320},"total_token_usage":{"input_tokens":2200,"cached_input_tokens":1700,"output_tokens":200,"total_tokens":2400}}}}"#.to_string(),
        ]
        .join("\n");
        std::fs::write(sess_dir.join("rollout-test.jsonl"), jsonl).unwrap();

        let got = collect_usage_with_roots(
            &UsageWindow {
                cli: UsageCli::Codex,
                cwd: &cwd,
                started_ms: ts_in - 10_000,
                ended_ms: ts_in + 10_000,
            },
            &UsageRoots {
                codex_sessions: Some(t.0.join("codex_sessions")),
                ..Default::default()
            },
        )
        .expect("codex usage collected");
        assert_eq!(got.cli, Some(UsageCli::Codex));
        assert_eq!(got.calls, 2);
        assert_eq!(got.input_tokens, 500);
        assert_eq!(got.output_tokens, 200);
        assert_eq!(got.cache_read_tokens, 1700);
        assert_eq!(got.cache_write_tokens, 10);
        assert_eq!(got.model.as_deref(), Some("gpt-5.3-codex"));
    }
}
