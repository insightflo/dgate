//! TODO 잔여 + 하위 에이전트 미실행 감지 시 살아 있는 리드를 깨우는 상태머신(`dg serve`).
//!
//! 발동 의도 — **리드 정체 또는 TODO 미등록 작업 상태를 자동 유도**:
//! 1. **리드 유휴 (`lead_idle`)**: 미완료 TODO ≥ 1건 + 하위 에이전트 0개 + 리드도 `done`/`idle` 유휴.
//! 2. **리드 단독 작업 (`lead_solo`)**: 미완료 TODO ≥ 2건(병렬 수행 가능) + 하위 에이전트 0개 + 리드 혼자 작업 중.
//! 3. **TODO 미등록 (`missing_todo`)**: 등록·감지된 체크박스 TODO 파일 자체가 없음 + 살아 있는 리드 존재 → `[dgate 자동 TODO 작성 요청]` 발송.
//! 4. **미등록 신규 작업 (`untracked_work`)**: 기존 TODO는 전부 완료(미완료 0건)인데 리드 또는 하위 워커가 활성 작업 중 → `[dgate 자동 TODO 작성 요청]` 발송.
//!
//! 안전 원칙:
//! - **기본 OFF**: `--auto-wake` 또는 웹 UI 저장소별 토글로 켠 저장소만 자동 발송.
//! - **살아 있는 `hc` 리드 전용**: 리드 세션 자체가 없으면 새 세션을 임의로 기동하지 않는다.
//! - **폭주 차단 3중 가드**: 유예 시간(`idle_grace_secs` 기본 60s / `solo_grace_secs` 기본 180s) + 쿨다운(`cooldown_secs`, 기본 300s)
//!   + 연속 깨우기 상한(`max_consecutive`, 기본 3회 — 하위 워커 기동이나 TODO 진전 시 자동 리셋).
//! - **인플라이트 잠금**: `hc send` 전송 중 중복 발송을 막고 SSE 폴러를 차단하지 않는다.

use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use dgate_core::footprint::{abbreviate_home, home_dir};
use serde_json::{json, Value};

pub const DEFAULT_IDLE_GRACE_SECS: u64 = 60;
pub const DEFAULT_SOLO_GRACE_SECS: u64 = 180;
pub const DEFAULT_COOLDOWN_SECS: u64 = 300;
pub const DEFAULT_MAX_CONSECUTIVE: u32 = 3;

const WAKE_STATE_VERSION: u32 = 1;
const WAKE_STATE_REL: &str = ".local/state/dgate/lead-wake.json";

/// 저장소별 자동 깨우기 토글의 기본 영속 파일 경로.
/// `$XDG_STATE_HOME`이 있으면 `<XDG_STATE_HOME>/dgate/lead-wake.json`, 없으면 `~/.local/state/dgate/lead-wake.json`.
pub fn default_wake_state_path() -> PathBuf {
    if let Some(xdg) = std::env::var_os("XDG_STATE_HOME") {
        let s = xdg.to_string_lossy();
        let trimmed = s.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("dgate").join("lead-wake.json");
        }
    }
    home_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join(WAKE_STATE_REL)
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeConfig {
    /// `--auto-wake` 지정 시 모든 관측 저장소에 기본 ON, 미지정 시 기본 OFF.
    pub default_enabled: bool,
    /// 리드 유휴(`lead_idle`) 상태가 이 시간(초) 이상 유지돼야 자동 깨움.
    pub idle_grace_secs: u64,
    /// 리드 단독 작업(`lead_solo`) 상태가 이 시간(초) 이상 유지돼야 자동 깨움(웨이브 전환·브리프 작성 오탐 방지).
    pub solo_grace_secs: u64,
    /// 같은 저장소 연속 자동 깨움 사이 최소 간격(초).
    pub cooldown_secs: u64,
    /// 하위 워커 기동·TODO 진전 없이 허용하는 최대 연속 자동 깨움 횟수(초과 시 안전 정지).
    pub max_consecutive: u32,
}

impl Default for WakeConfig {
    fn default() -> Self {
        Self {
            default_enabled: false,
            idle_grace_secs: DEFAULT_IDLE_GRACE_SECS,
            solo_grace_secs: DEFAULT_SOLO_GRACE_SECS,
            cooldown_secs: DEFAULT_COOLDOWN_SECS,
            max_consecutive: DEFAULT_MAX_CONSECUTIVE,
        }
    }
}

/// 터미널 상태가 사용자 응답·권한·인증 대기(대화형 블록) 상태인지 판정한다.
/// 앞뒤 공백을 제거하고 ASCII 대소문자를 무시한다.
pub fn is_wake_blocked_status(status: Option<&str>) -> bool {
    let Some(raw) = status else {
        return false;
    };
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "blocked" | "question" | "permission" | "auth" | "waiting" | "needs_input"
    )
}

/// 터미널 상태가 실제 활성 작업 중(`working` / `running` / `busy`)인지 엄격히 판정한다.
/// `blocked`·`waiting`·미지의 상태는 활성으로 취급하지 않는다.
pub fn is_wake_active_status(status: Option<&str>) -> bool {
    let Some(raw) = status else {
        return false;
    };
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "working" | "running" | "busy"
    )
}

/// `hc get <addr> --json` 출력에서 상태 문자열을 추출한다(문자열·객체 `{state, kind}` 모두 지원).
pub fn parse_hc_get_status(raw: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    match parsed.get("status") {
        Some(Value::String(s)) => {
            let t = s.trim();
            (!t.is_empty()).then(|| t.to_string())
        }
        Some(Value::Object(obj)) => {
            for key in ["state", "kind"] {
                if let Some(s) = obj.get(key).and_then(Value::as_str) {
                    let t = s.trim();
                    if !t.is_empty() {
                        return Some(t.to_string());
                    }
                }
            }
            None
        }
        _ => None,
    }
}

/// `hc get <addr> --json` 출력이 대화형 블록 상태면 정규화된 상태 라벨을 반환한다.
pub fn hc_get_blocked_reason(raw: &str) -> Option<String> {
    let parsed: Value = serde_json::from_str(raw).ok()?;
    match parsed.get("status") {
        Some(Value::String(s)) => {
            is_wake_blocked_status(Some(s)).then(|| s.trim().to_ascii_lowercase())
        }
        Some(Value::Object(obj)) => {
            for key in ["state", "kind"] {
                if let Some(s) = obj.get(key).and_then(Value::as_str) {
                    if is_wake_blocked_status(Some(s)) {
                        return Some(s.trim().to_ascii_lowercase());
                    }
                }
            }
            None
        }
        _ => None,
    }
}

fn is_blocked_refusal_code(raw: &str) -> bool {
    matches!(
        raw.trim().to_ascii_lowercase().as_str(),
        "blocked"
            | "needs_input"
            | "dialog"
            | "permission"
            | "permission_prompt"
            | "permission_dialog"
            | "question"
            | "ask_question"
            | "askquestion"
            | "auth"
            | "auth_required"
    )
}

fn collect_refusal_text(val: &Value, out: &mut Vec<String>) {
    match val {
        Value::String(s) => out.push(s.clone()),
        Value::Object(obj) => {
            for key in ["error", "reason", "message"] {
                if let Some(v) = obj.get(key) {
                    collect_refusal_text(v, out);
                }
            }
        }
        _ => {}
    }
}

/// `hc send` 응답(JSON 또는 일반 텍스트)이 OS 권한 오류가 아닌 대화형 블록 거절인지 엄격히 판정한다.
/// OS/spawn 오류(`Permission denied (os error 13)`, HTTP `401 unauthorized` 등)는 호출부에서 건네지 않는다.
pub fn is_hc_send_blocked_refusal(raw: &str) -> bool {
    let text = if let Ok(v) = serde_json::from_str::<Value>(raw) {
        if v.get("blocked").and_then(Value::as_bool) == Some(true) {
            return true;
        }
        if hc_get_blocked_reason(raw).is_some() {
            return true;
        }
        for key in ["code", "kind"] {
            if v.get(key)
                .and_then(Value::as_str)
                .is_some_and(is_blocked_refusal_code)
            {
                return true;
            }
        }
        if let Some(err_obj) = v.get("error").and_then(Value::as_object) {
            for key in ["code", "kind"] {
                if err_obj
                    .get(key)
                    .and_then(Value::as_str)
                    .is_some_and(is_blocked_refusal_code)
                {
                    return true;
                }
            }
        }
        let mut parts = Vec::new();
        for key in ["error", "reason", "message"] {
            if let Some(val) = v.get(key) {
                collect_refusal_text(val, &mut parts);
            }
        }
        if parts.is_empty() {
            return false;
        }
        parts.join(" ")
    } else {
        raw.to_string()
    };

    let lower = text.to_ascii_lowercase();
    for phrase in [
        "permission prompt",
        "permission dialog",
        "waiting for",
        "needs input",
        "needs_input",
        "askquestion",
        "ask_question",
        "auth prompt",
        "auth dialog",
        "auth required",
        "auth_required",
    ] {
        if lower.contains(phrase) {
            return true;
        }
    }
    lower
        .split(|c: char| !c.is_ascii_alphanumeric() && c != '_')
        .any(|tok| {
            matches!(
                tok,
                "blocked" | "dialog" | "question" | "needs_input" | "askquestion" | "ask_question" | "auth_required"
            )
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeOutcome {
    Sent,
    SkippedBlocked,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadCandidate {
    pub address: String,
    pub cli: String,
    /// true면 리드가 현재 작업 중(`working`/`running`/`busy`), false면 유휴 또는 블록.
    pub active: bool,
    /// true면 리드가 `AskQuestion`/권한/인증 대기 등 대화형 블록 상태 — 깨우기 전송 금지.
    pub blocked: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoWakeObservation {
    /// 정규화된 저장소 루트 절대경로.
    pub repo_key: String,
    pub repo_name: String,
    pub source_name: Option<String>,
    pub done: usize,
    pub total: usize,
    /// 미완료 TODO 상위 5건 제목.
    pub open_samples: Vec<String>,
    /// 이 저장소(또는 이 저장소 리드 산하)에서 현재 실행 중인 **하위 에이전트** 수(리드 본인은 제외).
    pub active_sub_agents: usize,
    /// 깨울 수 있는 살아 있는 `hc` 리드(`done`/`idle` 또는 단독 작업 중인 `working`, `pid:` 제외).
    pub live_lead: Option<LeadCandidate>,
}

impl RepoWakeObservation {
    pub fn remaining(&self) -> usize {
        self.total.saturating_sub(self.done)
    }

    /// 이 저장소에서 체크박스 TODO 파일이 감지·등록되어 있는지 여부.
    pub fn has_todo(&self) -> bool {
        self.total > 0
            || self
                .source_name
                .as_deref()
                .is_some_and(|s| !s.trim().is_empty())
    }

    /// 현재 관측 상태가 자동 깨우기 대상이면 사유(`"lead_idle"`, `"lead_solo"`, `"missing_todo"`, `"untracked_work"`)를 반환한다.
    pub fn auto_wake_reason(&self) -> Option<&'static str> {
        let lead = self.live_lead.as_ref()?;
        if lead.blocked {
            // 대화형 블록(AskQuestion/권한/인증 대기) 상태의 리드는 모든 자동 깨우기 사유를 건너뛴다.
            return None;
        }
        if !self.has_todo() {
            // 체크박스 TODO 파일 자체가 없고 살아 있는 리드가 존재 → TODO 작성 요청 자동 발송 대상
            return Some("missing_todo");
        }
        let remaining = self.remaining();
        if remaining == 0 {
            // 기존 TODO는 전부 완료됐는데 리드 또는 하위 워커가 새 작업을 진행 중 → TODO 작성 요청
            return if lead.active || self.active_sub_agents > 0 {
                Some("untracked_work")
            } else {
                None
            };
        }
        if self.active_sub_agents > 0 {
            return None;
        }
        if !lead.active {
            // 리드마저 쉬고 있고 하위 에이전트도 0개 + 미완료 TODO >= 1건
            Some("lead_idle")
        } else if remaining >= 2 {
            // 리드 혼자 작업 중이고 하위 에이전트 0개 + 병렬 수행 가능한 TODO >= 2건
            Some("lead_solo")
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingWake {
    pub repo_key: String,
    pub repo_name: String,
    pub lead_address: String,
    pub message: String,
    pub remaining: usize,
    pub mode: &'static str,
    /// `"lead_idle"` | `"lead_solo"` | `"missing_todo"` | `"untracked_work"`
    pub reason: &'static str,
    pub attempt: u32,
    pub max_consecutive: u32,
}

#[derive(Debug, Default, Clone)]
struct RepoWakeState {
    enabled: Option<bool>,
    idle_since_ms: Option<i64>,
    last_wake_ms: Option<i64>,
    last_wake_addr: Option<String>,
    last_wake_mode: Option<&'static str>,
    last_wake_reason: Option<&'static str>,
    last_wake_ok: Option<bool>,
    last_wake_error: Option<String>,
    last_blocked_skip_ms: Option<i64>,
    last_blocked_skip_error: Option<String>,
    consecutive_wakes: u32,
    last_remaining: Option<usize>,
    last_done: Option<usize>,
    last_source_name: Option<String>,
    last_had_todo: Option<bool>,
    wake_count: u32,
    in_flight: bool,
}

#[derive(Default)]
struct Inner {
    states: HashMap<String, RepoWakeState>,
    observations: HashMap<String, RepoWakeObservation>,
}

pub struct WakeManager {
    config: WakeConfig,
    state_path: Option<PathBuf>,
    inner: Mutex<Inner>,
}

impl WakeManager {
    /// 순수 메모리 기반 생성(주로 단위 테스트용 — 디스크에 쓰지 않는다).
    pub fn new(config: WakeConfig) -> Self {
        Self {
            config,
            state_path: None,
            inner: Mutex::new(Inner::default()),
        }
    }

    /// 지정된 상태 파일(`lead-wake.json`)에서 저장소별 토글을 복원하고, 변경 시 원자적으로 저장한다.
    /// 파일이 아직 없으면 빈 상태로 시작하고, 손상된 JSON이면 경고를 출력한 뒤 안전하게 빈 상태로 기동한다.
    pub fn with_state_path(config: WakeConfig, state_path: PathBuf) -> Self {
        let mut inner = Inner::default();
        match load_persisted_toggles(&state_path) {
            Ok(toggles) => {
                for (repo_key, enabled) in toggles {
                    inner.states.insert(
                        repo_key,
                        RepoWakeState {
                            enabled: Some(enabled),
                            ..Default::default()
                        },
                    );
                }
            }
            Err(err) => {
                eprintln!(
                    "[dg serve] warning: failed to load auto-wake state from {}: {err}",
                    state_path.display()
                );
            }
        }
        Self {
            config,
            state_path: Some(state_path),
            inner: Mutex::new(inner),
        }
    }

    pub fn config(&self) -> &WakeConfig {
        &self.config
    }

    pub fn state_path(&self) -> Option<&Path> {
        self.state_path.as_deref()
    }

    /// 명시적으로 저장/복원된 저장소별 토글 수 `(enabled_count, disabled_count)`.
    pub fn persisted_toggle_counts(&self) -> (usize, usize) {
        let Ok(inner) = self.inner.lock() else {
            return (0, 0);
        };
        let mut on = 0usize;
        let mut off = 0usize;
        for st in inner.states.values() {
            match st.enabled {
                Some(true) => on += 1,
                Some(false) => off += 1,
                None => {}
            }
        }
        (on, off)
    }

    /// 저장소별 자동 깨우기 토글. 다시 켜면 연속 상한·이전 오류·유예 타이머를 초기화하고 디스크에 영속화한다.
    pub fn set_enabled(&self, repo_key: &str, enabled: bool) -> Value {
        let Ok(mut inner) = self.inner.lock() else {
            return json!({"repo": repo_key, "enabled": enabled, "persisted": false});
        };
        let st = inner.states.entry(repo_key.to_string()).or_default();
        st.enabled = Some(enabled);
        st.idle_since_ms = None;
        if enabled {
            st.consecutive_wakes = 0;
            st.last_wake_error = None;
        }
        let consecutive_wakes = st.consecutive_wakes;
        let (persisted, persist_error) = match self.state_path.as_deref() {
            Some(path) => match save_persisted_toggles(path, &inner.states) {
                Ok(()) => (true, None),
                Err(e) => {
                    eprintln!(
                        "[dg serve] warning: failed to save auto-wake state to {}: {e}",
                        path.display()
                    );
                    (false, Some(e))
                }
            },
            None => (false, None),
        };
        let mut out = json!({
            "repo": repo_key,
            "enabled": enabled,
            "consecutive_wakes": consecutive_wakes,
            "max_consecutive": self.config.max_consecutive,
            "persisted": persisted,
        });
        if let Some(err) = persist_error {
            out["persist_error"] = json!(err);
        }
        out
    }

    /// 스냅숏 관측 결과를 평가해 대시보드 표시용 JSON과 즉시 발송할 자동 깨움 목록을 반환한다.
    pub fn evaluate(
        &self,
        observations: &[RepoWakeObservation],
        now_ms: i64,
    ) -> (Value, Vec<PendingWake>) {
        let Ok(mut inner) = self.inner.lock() else {
            return (
                json!({"default_enabled": self.config.default_enabled, "repos": {}}),
                Vec::new(),
            );
        };
        let idle_grace_ms = (self.config.idle_grace_secs as i64).saturating_mul(1000);
        let solo_grace_ms = (self.config.solo_grace_secs as i64).saturating_mul(1000);
        let cooldown_ms = (self.config.cooldown_secs as i64).saturating_mul(1000);

        let mut repos_json: BTreeMap<String, Value> = BTreeMap::new();
        let mut due: Vec<PendingWake> = Vec::new();

        for obs in observations {
            inner.observations.insert(obs.repo_key.clone(), obs.clone());
            let st = inner.states.entry(obs.repo_key.clone()).or_default();
            let remaining = obs.remaining();
            let has_todo = obs.has_todo();
            let enabled = st.enabled.unwrap_or(self.config.default_enabled);

            // TODO 미등록 → 등록 전환 또는 미완료 0건(untracked_work) → 신규 미완료 TODO 추가 시 카운터·유예 리셋.
            if (st.last_had_todo == Some(false) && has_todo)
                || (st.last_remaining == Some(0) && remaining > 0)
            {
                st.consecutive_wakes = 0;
                st.idle_since_ms = None;
            }
            st.last_had_todo = Some(has_todo);

            let mut grace_rem_secs = 0u64;
            let mut cooldown_rem_secs = 0u64;
            let trigger_reason = obs.auto_wake_reason();

            let lead_blocked = obs.live_lead.as_ref().is_some_and(|l| l.blocked);
            if !lead_blocked {
                if has_todo {
                    // 모든 비블록 상태(lead_working·lead_idle·lead_solo·no_lead 포함)에서
                    // TODO 진전(remaining 감소·done 증가), 신규 추가(remaining 증가),
                    // 또는 TODO 소스 파일/날짜 변경을 감지하면 연속 깨움 상한과 유예를 리셋한다.
                    // (단순 주석 수정이나 mtime 변경만으로는 리셋하지 않아 오탐 폭주를 막는다.)
                    let todo_changed = st
                        .last_remaining
                        .is_some_and(|prev| prev > 0 && remaining != prev)
                        || st.last_done.is_some_and(|prev| obs.done > prev)
                        || st.last_source_name.as_deref().is_some_and(|prev| {
                            obs.source_name
                                .as_deref()
                                .is_some_and(|cur| !cur.trim().is_empty() && cur != prev)
                        });
                    if todo_changed {
                        st.consecutive_wakes = 0;
                        st.idle_since_ms = None;
                    }
                    st.last_remaining = Some(remaining);
                    st.last_done = Some(obs.done);
                    if let Some(cur) = obs.source_name.as_deref().filter(|s| !s.trim().is_empty()) {
                        st.last_source_name = Some(cur.to_string());
                    }
                } else {
                    st.last_remaining = None;
                    st.last_done = None;
                    st.last_source_name = None;
                }
            }
            let state_label = if lead_blocked {
                // 대화형 블록 상태: 자동 깨우기 일시 중지, 유예 타이머 리셋, consecutive_wakes 보존.
                st.idle_since_ms = None;
                "blocked"
            } else if has_todo && remaining == 0 && trigger_reason.is_none() {
                st.idle_since_ms = None;
                st.consecutive_wakes = 0;
                "complete"
            } else if has_todo && remaining > 0 && obs.active_sub_agents > 0 {
                // 미완료 TODO가 등록된 상태에서 하위 에이전트가 병렬·실제 작업 중 → 타이머·상한 즉시 리셋.
                st.idle_since_ms = None;
                st.consecutive_wakes = 0;
                "working"
            } else if let Some(ref lead) = obs.live_lead {
                if let Some(reason) = trigger_reason {
                    let idle_since = *st.idle_since_ms.get_or_insert(now_ms);
                    let idle_elapsed = now_ms.saturating_sub(idle_since);
                    let grace_ms = if reason == "lead_solo" {
                        solo_grace_ms
                    } else {
                        idle_grace_ms
                    };

                    if st.in_flight {
                        "waking"
                    } else if !enabled {
                        "paused"
                    } else if st.consecutive_wakes >= self.config.max_consecutive {
                        "capped"
                    } else if let Some(last_ms) = st.last_wake_ms {
                        let cd_elapsed = now_ms.saturating_sub(last_ms);
                        if cd_elapsed < cooldown_ms {
                            cooldown_rem_secs =
                                ((cooldown_ms - cd_elapsed + 999) / 1000).max(1) as u64;
                            "cooldown"
                        } else if idle_elapsed < grace_ms {
                            grace_rem_secs =
                                ((grace_ms - idle_elapsed + 999) / 1000).max(1) as u64;
                            "grace"
                        } else {
                            st.in_flight = true;
                            due.push(PendingWake {
                                repo_key: obs.repo_key.clone(),
                                repo_name: obs.repo_name.clone(),
                                lead_address: lead.address.clone(),
                                message: build_wake_message(obs, "auto", reason),
                                remaining,
                                mode: "auto",
                                reason,
                                attempt: st.consecutive_wakes + 1,
                                max_consecutive: self.config.max_consecutive,
                            });
                            "waking"
                        }
                    } else if idle_elapsed < grace_ms {
                        grace_rem_secs = ((grace_ms - idle_elapsed + 999) / 1000).max(1) as u64;
                        "grace"
                    } else {
                        st.in_flight = true;
                        due.push(PendingWake {
                            repo_key: obs.repo_key.clone(),
                            repo_name: obs.repo_name.clone(),
                            lead_address: lead.address.clone(),
                            message: build_wake_message(obs, "auto", reason),
                            remaining,
                            mode: "auto",
                            reason,
                            attempt: st.consecutive_wakes + 1,
                            max_consecutive: self.config.max_consecutive,
                        });
                        "waking"
                    }
                } else {
                    // 잔여 TODO 1건 + 리드가 직접 작업 중 (병렬 수행 조건 아님)
                    st.idle_since_ms = None;
                    "lead_working"
                }
            } else {
                st.idle_since_ms = None;
                "no_lead"
            };

            let lead_address = obs.live_lead.as_ref().map(|l| l.address.clone());
            let lead_cli = obs.live_lead.as_ref().map(|l| l.cli.clone());
            let lead_active = obs.live_lead.as_ref().map(|l| l.active).unwrap_or(false);
            let any_lead_exists = obs.live_lead.is_some();
            repos_json.insert(
                obs.repo_key.clone(),
                json!({
                    "repo": obs.repo_name,
                    "enabled": enabled,
                    "state": state_label,
                    "trigger_reason": trigger_reason,
                    "has_todo": has_todo,
                    "remaining": remaining,
                    "done": obs.done,
                    "total": obs.total,
                    "active_sub_agents": obs.active_sub_agents,
                    // 하위 호환 별칭(active_agents = 실행 중인 하위 에이전트 수)
                    "active_agents": obs.active_sub_agents,
                    "lead_address": lead_address,
                    "lead_cli": lead_cli,
                    "lead_active": lead_active,
                    "lead_blocked": lead_blocked,
                    "any_lead_exists": any_lead_exists,
                    "grace_remaining_secs": grace_rem_secs,
                    "cooldown_remaining_secs": cooldown_rem_secs,
                    "consecutive_wakes": st.consecutive_wakes,
                    "max_consecutive": self.config.max_consecutive,
                    "wake_count": st.wake_count,
                    "last_wake_ms": st.last_wake_ms,
                    "last_wake_at": st.last_wake_ms.map(format_hms_kst),
                    "last_wake_addr": st.last_wake_addr,
                    "last_wake_mode": st.last_wake_mode,
                    "last_wake_reason": st.last_wake_reason,
                    "last_wake_ok": st.last_wake_ok,
                    "last_wake_error": st.last_wake_error,
                    "last_blocked_skip_ms": st.last_blocked_skip_ms,
                    "last_blocked_skip_error": st.last_blocked_skip_error,
                }),
            );
        }

        // 관측 목록에 잠시 없더라도 사용자가 수동 토글해 둔 저장소의 enabled 상태는 UI에 보존한다.
        for (repo_key, st) in &inner.states {
            if repos_json.contains_key(repo_key) {
                continue;
            }
            if let Some(enabled) = st.enabled {
                repos_json.insert(
                    repo_key.clone(),
                    json!({
                        "enabled": enabled,
                        "state": "no_lead",
                        "trigger_reason": Value::Null,
                        "has_todo": false,
                        "remaining": 0,
                        "done": 0,
                        "total": 0,
                        "active_sub_agents": 0,
                        "active_agents": 0,
                        "lead_address": Value::Null,
                        "lead_cli": Value::Null,
                        "lead_active": false,
                        "lead_blocked": false,
                        "any_lead_exists": false,
                        "grace_remaining_secs": 0,
                        "cooldown_remaining_secs": 0,
                        "consecutive_wakes": st.consecutive_wakes,
                        "max_consecutive": self.config.max_consecutive,
                        "wake_count": st.wake_count,
                        "last_wake_ms": st.last_wake_ms,
                        "last_wake_at": st.last_wake_ms.map(format_hms_kst),
                        "last_wake_addr": st.last_wake_addr,
                        "last_wake_mode": st.last_wake_mode,
                        "last_wake_reason": st.last_wake_reason,
                        "last_wake_ok": st.last_wake_ok,
                        "last_wake_error": st.last_wake_error,
                        "last_blocked_skip_ms": st.last_blocked_skip_ms,
                        "last_blocked_skip_error": st.last_blocked_skip_error,
                    }),
                );
            }
        }

        let summary = json!({
            "default_enabled": self.config.default_enabled,
            "idle_grace_secs": self.config.idle_grace_secs,
            "solo_grace_secs": self.config.solo_grace_secs,
            "cooldown_secs": self.config.cooldown_secs,
            "max_consecutive": self.config.max_consecutive,
            "state_file": self
                .state_path
                .as_deref()
                .map(|p| abbreviate_home(&p.to_string_lossy())),
            "repos": repos_json,
        });
        (summary, due)
    }

    /// 수동 '리드 깨우기' 요청을 검증·예약한다(`in_flight = true`).
    /// 살아 있는 `hc` 리드가 없거나(새 세션 미기동) 하위 에이전트가 이미 실행 중이면 거절한다.
    /// 리드 혼자 작업 중(`lead.active == true`)이라도 하위 에이전트가 0이면 수동 깨우기를 허용한다.
    pub fn begin_manual_wake(
        &self,
        repo_key: &str,
        explicit_addr: Option<&str>,
        force: bool,
    ) -> Result<PendingWake, (&'static str, String)> {
        let Ok(mut inner) = self.inner.lock() else {
            return Err(("internal", "wake state lock unavailable".to_string()));
        };
        let Some(obs) = inner.observations.get(repo_key).cloned() else {
            return Err((
                "no_lead",
                "이 저장소의 활성 상태 또는 살아 있는 리드 세션(hc)이 아직 관측되지 않았습니다."
                    .to_string(),
            ));
        };
        let has_todo = obs.has_todo();
        let remaining = obs.remaining();
        let lead_working = obs.live_lead.as_ref().map(|l| l.active).unwrap_or(false);
        let (target_addr, lead_active) = match explicit_addr.map(str::trim).filter(|s| !s.is_empty()) {
            Some(addr) => {
                // 명시된 대상이 주 리드이고 블록된 경우에만 거절한다 — 다른 비블록 보조 리드는 수동 깨우기 허용.
                if obs
                    .live_lead
                    .as_ref()
                    .is_some_and(|l| l.address == addr && l.blocked)
                {
                    return Err((
                        "blocked",
                        "리드 터미널이 사용자 응답·권한 대기(blocked) 상태라 깨우기 메시지를 보내지 않았습니다."
                            .to_string(),
                    ));
                }
                (addr.to_string(), lead_working)
            }
            None => match obs.live_lead.as_ref() {
                Some(lead) if lead.blocked => {
                    return Err((
                        "blocked",
                        "리드 터미널이 사용자 응답·권한 대기(blocked) 상태라 깨우기 메시지를 보내지 않았습니다."
                            .to_string(),
                    ));
                }
                Some(lead) => (lead.address.clone(), lead.active),
                None => {
                    return Err((
                        "no_lead",
                        "이 저장소에 살아 있는 리드 세션(hc)이 없습니다. 새 세션은 자동 기동하지 않습니다."
                            .to_string(),
                    ));
                }
            },
        };
        let untracked_active = has_todo && remaining == 0 && (lead_working || obs.active_sub_agents > 0);
        if has_todo && remaining == 0 && !untracked_active && !force {
            return Err(("no_todo", "미완료 TODO 항목이 없습니다.".to_string()));
        }
        if has_todo && remaining > 0 && obs.active_sub_agents > 0 && !force {
            return Err((
                "busy",
                format!(
                    "현재 실행 중인 하위 에이전트가 {}개 있어 깨우지 않았습니다.",
                    obs.active_sub_agents
                ),
            ));
        }
        let reason = if !has_todo {
            "missing_todo"
        } else if remaining == 0 {
            "untracked_work"
        } else if lead_active {
            "lead_solo"
        } else {
            "lead_idle"
        };
        let st = inner.states.entry(repo_key.to_string()).or_default();
        if st.in_flight {
            return Err(("in_flight", "이미 리드 깨우기 전송이 진행 중입니다.".to_string()));
        }
        st.in_flight = true;
        Ok(PendingWake {
            repo_key: obs.repo_key.clone(),
            repo_name: obs.repo_name.clone(),
            lead_address: target_addr,
            message: build_wake_message(&obs, "manual", reason),
            remaining,
            mode: "manual",
            reason,
            attempt: 1,
            max_consecutive: self.config.max_consecutive,
        })
    }

    /// `hc send` 실행 완료 후 상태를 갱신하고 `in_flight` 잠금을 해제한다.
    /// `WakeOutcome::SkippedBlocked`인 경우 기존 `last_wake_*` 타임스탬프 쌍·`consecutive_wakes`·쿨다운을 보존하고
    /// `last_blocked_skip_*` 필드만 별도로 기록하며 유예 타이머만 리셋한다.
    pub fn finish_wake(
        &self,
        repo_key: &str,
        addr: &str,
        mode: &'static str,
        reason: &'static str,
        outcome: WakeOutcome,
        error: Option<String>,
        now_ms: i64,
    ) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let st = inner.states.entry(repo_key.to_string()).or_default();
        st.in_flight = false;
        st.idle_since_ms = None;
        match outcome {
            WakeOutcome::Sent => {
                st.last_wake_ms = Some(now_ms);
                st.last_wake_addr = Some(addr.to_string());
                st.last_wake_mode = Some(mode);
                st.last_wake_reason = Some(reason);
                st.last_wake_ok = Some(true);
                st.last_wake_error = error;
                st.wake_count = st.wake_count.saturating_add(1);
                if mode == "auto" {
                    st.consecutive_wakes = st.consecutive_wakes.saturating_add(1);
                } else {
                    st.consecutive_wakes = 0;
                }
            }
            WakeOutcome::SkippedBlocked => {
                st.last_blocked_skip_ms = Some(now_ms);
                st.last_blocked_skip_error = error;
            }
            WakeOutcome::Failed => {
                st.last_wake_ms = Some(now_ms);
                st.last_wake_addr = Some(addr.to_string());
                st.last_wake_mode = Some(mode);
                st.last_wake_reason = Some(reason);
                st.last_wake_ok = Some(false);
                st.last_wake_error = error;
                if mode == "auto" {
                    st.consecutive_wakes = st.consecutive_wakes.saturating_add(1);
                } else {
                    st.consecutive_wakes = 0;
                }
            }
        }
    }
}

/// 리드 터미널(`hc send`)로 전달할 상황별 깨우기 메시지(`lead_solo` | `lead_idle` | `missing_todo` | `untracked_work`).
pub fn build_wake_message(obs: &RepoWakeObservation, mode: &str, reason: &str) -> String {
    if reason == "missing_todo" {
        let tag = if mode == "auto" {
            "[dgate 자동 TODO 작성 요청]"
        } else {
            "[dgate TODO 작성 요청]"
        };
        return [
            format!("{tag} {}에 등록된 체크박스 TODO 파일이 없습니다.", obs.repo_name),
            "현재 진행 중이거나 예정된 작업 항목을 체크박스(`- [ ] ...`) 형식의 TODO 파일(예: `TODO.md` 또는 계획 문서)에 먼저 등록해 주세요.".to_string(),
            format!(
                "기본 자동감지 경로(`TODO.md`, `.sdd/`, `.todo-flow/`) 외의 위치에 만들었다면 `dg todo-location --repo \"{}\" -- \"<상대경로>\"`로 등록해 웹/TUI 할 일 패널에 연동해 주세요.",
                obs.repo_key
            ),
            "등록이 끝나면 TODO 항목에 따라 작업을 이어서 진행해 주세요.".to_string(),
        ]
        .join("\n");
    }
    if reason == "untracked_work" {
        let tag = if mode == "auto" {
            "[dgate 자동 TODO 작성 요청]"
        } else {
            "[dgate TODO 작성 요청]"
        };
        let src = obs
            .source_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!(" ({s})"))
            .unwrap_or_default();
        return [
            format!(
                "{tag} {}의 기존 TODO{}({}/{})는 모두 완료 상태(미완료 0건)이나 현재 리드 또는 하위 워커가 미등록 작업을 진행 중입니다.",
                obs.repo_name, src, obs.done, obs.total
            ),
            "현재 진행 중인 새 작업·후속 항목을 체크박스(`- [ ] ...`) 형식으로 TODO 파일에 먼저 등록한 뒤 작업을 이어서 진행해 주세요.".to_string(),
        ]
        .join("\n");
    }
    let tag = match (mode, reason) {
        ("auto", "lead_solo") => "[dgate 병렬 배차 깨우기]",
        ("auto", _) => "[dgate 자동 깨우기]",
        (_, "lead_solo") => "[dgate 병렬 배차 요청]",
        _ => "[dgate 리드 깨우기]",
    };
    let src = obs
        .source_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    let header = if reason == "lead_solo" {
        format!(
            "{tag} {}에 미완료 TODO {}건{}이 남아 있으나 현재 리드 혼자 작업 중이고 실행 중인 하위 에이전트가 0개입니다.",
            obs.repo_name,
            obs.remaining(),
            src
        )
    } else {
        format!(
            "{tag} {}에 미완료 TODO {}건{}이 남아 있고 현재 실행 중인 하위 에이전트와 리드가 모두 유휴 상태입니다.",
            obs.repo_name,
            obs.remaining(),
            src
        )
    };
    let mut lines = vec![header];
    if !obs.open_samples.is_empty() {
        lines.push("남은 항목(상위):".to_string());
        for item in obs.open_samples.iter().take(5) {
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                lines.push(format!("- {trimmed}"));
            }
        }
    }
    let guidance = if reason == "lead_solo" {
        "파일 영역이 겹치지 않는 TODO들을 격리 워크트리·하위 워커(dg dispatch / hc run)로 병렬 배차해 끝까지 완료해 주세요. 파일 3개 이상 탐색·코드 구조/CI 로그 조사는 `dg explore`로, 구현·단순 수정(P2/P3 포함)은 하위 코더로 위임하고 리드는 계획·배차·통합에만 집중하세요. 깨워서 작업을 재개하는 것이므로 설계·선택지가 나와도 사용자 결정을 기다리며 멈추지 말고, 권장안(합리적 기본값)으로 자율 결정해 연속 진행한 뒤 최종 보고에 결정 내용만 정리해 주세요. (단, 되돌리기 어려운 파괴적 외부 작업이나 로컬에 없는 인증 정보·시크릿이 꼭 필요한 항목만 건너뛰고 나머지 TODO를 계속 진행하세요.)"
    } else {
        "현재 상태를 확인하고 남은 TODO를 끝까지 연속 진행해 주세요. 독립 작업이 2건 이상이면 격리 워크트리·하위 워커(dg dispatch / hc run)로 병렬 배차하세요. 파일 3개 이상 탐색·코드 구조/CI 로그 조사는 `dg explore`로, 구현·단순 수정(P2/P3 포함)은 하위 코더로 위임하고 리드는 계획·배차·통합에만 집중하세요. 깨워서 작업을 시키는 것이므로 중간에 사용자 확인·결정을 물으며 멈추지 말고, 권장안(합리적 기본값)으로 자율 선택해 완료까지 진행한 뒤 최종 보고에 결정 내역을 요약해 주세요. (되돌리기 어려운 파괴적 외부 작업이나 누락된 인증·시크릿이 필요한 항목만 건너뛰고 나머지 TODO를 계속 처리하세요.)"
    };
    lines.push(guidance.to_string());
    lines.join("\n")
}

fn load_persisted_toggles(path: &Path) -> Result<BTreeMap<String, bool>, String> {
    let raw = match fs::read_to_string(path) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(e) => return Err(format!("read error: {e}")),
    };
    if raw.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    let parsed: Value = serde_json::from_str(&raw).map_err(|e| format!("invalid JSON: {e}"))?;
    let repos = parsed
        .get("repos")
        .and_then(Value::as_object)
        .ok_or_else(|| "missing object field \"repos\"".to_string())?;
    let mut out = BTreeMap::new();
    for (raw_key, val) in repos {
        let Some(enabled) = val.as_bool() else {
            continue;
        };
        let key = raw_key.trim();
        if key.is_empty() {
            continue;
        }
        let normalized = fs::canonicalize(key)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| key.to_string());
        out.insert(normalized, enabled);
    }
    Ok(out)
}

fn save_persisted_toggles(
    path: &Path,
    states: &HashMap<String, RepoWakeState>,
) -> Result<(), String> {
    let mut repos: BTreeMap<String, bool> = BTreeMap::new();
    for (repo_key, st) in states {
        if let Some(enabled) = st.enabled {
            let key = repo_key.trim();
            if !key.is_empty() {
                repos.insert(key.to_string(), enabled);
            }
        }
    }
    let payload = json!({
        "version": WAKE_STATE_VERSION,
        "repos": repos,
    });
    let mut body = serde_json::to_string_pretty(&payload).map_err(|e| e.to_string())?;
    body.push('\n');

    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("create dir {} failed: {e}", parent.display()))?;
    }
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("lead-wake.json");
    let tmp = path.with_file_name(format!(".{file_name}.{}.tmp", std::process::id()));
    if let Err(e) = fs::write(&tmp, body) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("write tmp {} failed: {e}", tmp.display()));
    }
    if let Err(e) = fs::rename(&tmp, path) {
        let _ = fs::remove_file(&tmp);
        return Err(format!("rename to {} failed: {e}", path.display()));
    }
    Ok(())
}

fn format_hms_kst(ms: i64) -> String {
    let secs = (ms / 1000).rem_euclid(86_400);
    let local = (secs + 9 * 3600) % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        local / 3600,
        (local % 3600) / 60,
        local % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obs(
        remaining: usize,
        active_sub_agents: usize,
        live_lead: Option<(&str, bool)>,
    ) -> RepoWakeObservation {
        RepoWakeObservation {
            repo_key: "/tmp/sample-repo".to_string(),
            repo_name: "sample-repo".to_string(),
            source_name: Some("TODO.md".to_string()),
            done: 2,
            total: 2 + remaining,
            open_samples: (1..=remaining.min(3))
                .map(|i| format!("남은 작업 {i}"))
                .collect(),
            active_sub_agents,
            live_lead: live_lead.map(|(a, active)| LeadCandidate {
                address: a.to_string(),
                cli: "pi".to_string(),
                active,
                blocked: false,
            }),
        }
    }

    #[test]
    fn disabled_by_default_reports_paused_without_firing() {
        let mgr = WakeManager::new(WakeConfig::default());
        let o = obs(3, 0, Some(("t10", false)));
        let (summary, due) = mgr.evaluate(&[o.clone()], 1_000_000);
        assert!(due.is_empty());
        assert_eq!(summary["repos"]["/tmp/sample-repo"]["state"], "paused");
        assert_eq!(summary["repos"]["/tmp/sample-repo"]["trigger_reason"], "lead_idle");
        assert_eq!(summary["repos"]["/tmp/sample-repo"]["enabled"], false);
        // 유예 시간이 아무리 지나도 OFF 상태면 자동 발송되지 않는다.
        let (_, due2) = mgr.evaluate(&[o], 1_500_000);
        assert!(due2.is_empty());
    }

    #[test]
    fn solo_working_lead_with_parallelizable_todos_triggers_auto_wake() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: true,
            idle_grace_secs: 60,
            solo_grace_secs: 180,
            cooldown_secs: 300,
            max_consecutive: 3,
        });
        // 리드 혼자 작업 중(active=true) + 하위 에이전트 0개 + 미완료 TODO 1건 → 병렬 대상 아님(lead_working, 미발송)
        let single = obs(1, 0, Some(("t10", true)));
        let (s_single, due_single) = mgr.evaluate(&[single.clone()], 1_000_000);
        assert!(due_single.is_empty());
        assert_eq!(s_single["repos"]["/tmp/sample-repo"]["state"], "lead_working");
        let (_, due_single2) = mgr.evaluate(&[single], 1_300_000);
        assert!(due_single2.is_empty());

        // 리드 혼자 작업 중(active=true) + 하위 에이전트 0개 + 미완료 TODO 2건 → lead_solo 180s 유예 시작!
        let solo = obs(2, 0, Some(("t10", true)));
        let (s0, due0) = mgr.evaluate(&[solo.clone()], 2_000_000);
        assert!(due0.is_empty());
        assert_eq!(s0["repos"]["/tmp/sample-repo"]["state"], "grace");
        assert_eq!(s0["repos"]["/tmp/sample-repo"]["trigger_reason"], "lead_solo");
        assert_eq!(s0["repos"]["/tmp/sample-repo"]["grace_remaining_secs"], 180);
        assert_eq!(s0["solo_grace_secs"], 180);

        // 60초·179초 경과 시점에는 아직 웨이브 전환 유예 중(미발송)
        let (s_mid, due_mid) = mgr.evaluate(&[solo.clone()], 2_179_000);
        assert!(due_mid.is_empty());
        assert_eq!(s_mid["repos"]["/tmp/sample-repo"]["state"], "grace");
        assert_eq!(s_mid["repos"]["/tmp/sample-repo"]["grace_remaining_secs"], 1);

        // 180초 경과 → 병렬 배차 깨우기 자동 발송!
        let (s1, due1) = mgr.evaluate(&[solo], 2_180_000);
        assert_eq!(due1.len(), 1);
        assert_eq!(due1[0].lead_address, "t10");
        assert_eq!(due1[0].reason, "lead_solo");
        assert!(due1[0].message.contains("[dgate 병렬 배차 깨우기]"));
        assert!(due1[0].message.contains("리드 혼자 작업 중"));
        assert!(due1[0].message.contains("권장안(합리적 기본값)으로 자율 결정"));
        assert!(due1[0].message.contains("dg explore"));
        assert_eq!(s1["repos"]["/tmp/sample-repo"]["state"], "waking");
    }

    #[test]
    fn auto_wake_waits_grace_fires_once_then_cooldown_and_caps() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: false,
            idle_grace_secs: 60,
            solo_grace_secs: 180,
            cooldown_secs: 300,
            max_consecutive: 2,
        });
        mgr.set_enabled("/tmp/sample-repo", true);
        let o = obs(2, 0, Some(("t10", false)));

        // t=0: 유예 시작(60s 남음)
        let (s0, due0) = mgr.evaluate(&[o.clone()], 1_000_000);
        assert!(due0.is_empty());
        assert_eq!(s0["repos"]["/tmp/sample-repo"]["state"], "grace");
        assert_eq!(s0["repos"]["/tmp/sample-repo"]["grace_remaining_secs"], 60);

        // t=59s: 아직 유예 중
        let (s1, due1) = mgr.evaluate(&[o.clone()], 1_059_000);
        assert!(due1.is_empty());
        assert_eq!(s1["repos"]["/tmp/sample-repo"]["state"], "grace");
        assert_eq!(s1["repos"]["/tmp/sample-repo"]["grace_remaining_secs"], 1);

        // t=60s: 첫 자동 깨움 발송!
        let (s2, due2) = mgr.evaluate(&[o.clone()], 1_060_000);
        assert_eq!(due2.len(), 1);
        assert_eq!(due2[0].lead_address, "t10");
        assert_eq!(due2[0].reason, "lead_idle");
        assert_eq!(due2[0].attempt, 1);
        assert_eq!(s2["repos"]["/tmp/sample-repo"]["state"], "waking");

        // 인플라이트 중 중복 발송 차단
        let (s_inflight, due_inflight) = mgr.evaluate(&[o.clone()], 1_065_000);
        assert!(due_inflight.is_empty());
        assert_eq!(s_inflight["repos"]["/tmp/sample-repo"]["state"], "waking");

        // 전송 완료 → 쿨다운 진입(300s)
        mgr.finish_wake("/tmp/sample-repo", "t10", "auto", "lead_idle", WakeOutcome::Sent, None, 1_066_000);
        let (s3, due3) = mgr.evaluate(&[o.clone()], 1_100_000);
        assert!(due3.is_empty());
        assert_eq!(s3["repos"]["/tmp/sample-repo"]["state"], "cooldown");
        assert_eq!(s3["repos"]["/tmp/sample-repo"]["wake_count"], 1);
        assert_eq!(s3["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 1);

        // 쿨다운 경과(300s) + 유예 경과(60s) 후 2차 자동 깨움
        let (_, due4) = mgr.evaluate(&[o.clone()], 1_400_000);
        assert_eq!(due4.len(), 1);
        assert_eq!(due4[0].attempt, 2);
        mgr.finish_wake("/tmp/sample-repo", "t10", "auto", "lead_idle", WakeOutcome::Sent, None, 1_401_000);

        // max_consecutive(2) 도달 → 이후 진전 없으면 capped로 안전 정지
        let (s5, due5) = mgr.evaluate(&[o], 2_000_000);
        assert!(due5.is_empty());
        assert_eq!(s5["repos"]["/tmp/sample-repo"]["state"], "capped");
    }

    #[test]
    fn active_sub_agents_or_todo_progress_resets_cap_and_grace() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: true,
            idle_grace_secs: 30,
            solo_grace_secs: 30,
            cooldown_secs: 60,
            max_consecutive: 1,
        });
        let solo = obs(3, 0, Some(("t10", true)));
        let _ = mgr.evaluate(&[solo.clone()], 100_000);
        let (_, due) = mgr.evaluate(&[solo.clone()], 131_000);
        assert_eq!(due.len(), 1);
        mgr.finish_wake("/tmp/sample-repo", "t10", "auto", "lead_solo", WakeOutcome::Sent, None, 132_000);
        // 상한 1회 도달 → capped
        let (s_cap, due_cap) = mgr.evaluate(&[solo.clone()], 300_000);
        assert!(due_cap.is_empty());
        assert_eq!(s_cap["repos"]["/tmp/sample-repo"]["state"], "capped");

        // 하위 에이전트가 투입됨 → working + consecutive_wakes 리셋
        let with_worker = obs(3, 1, Some(("t10", true)));
        let (s_work, _) = mgr.evaluate(&[with_worker], 310_000);
        assert_eq!(s_work["repos"]["/tmp/sample-repo"]["state"], "working");
        assert_eq!(s_work["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 0);

        // TODO가 3 → 2로 줄었을 때도 cap 리셋
        let _ = mgr.evaluate(&[solo.clone()], 400_000);
        let (_, due2) = mgr.evaluate(&[solo.clone()], 431_000);
        assert_eq!(due2.len(), 1);
        mgr.finish_wake("/tmp/sample-repo", "t10", "auto", "lead_solo", WakeOutcome::Sent, None, 432_000);
        let progressed = obs(2, 0, Some(("t10", true)));
        let (s_prog, _) = mgr.evaluate(&[progressed], 500_000);
        assert_eq!(s_prog["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 0);
    }

    #[test]
    fn no_live_lead_and_manual_wake_guards() {
        let mgr = WakeManager::new(WakeConfig::default());
        // 살아 있는 리드가 없으면 no_lead + 수동 깨우기도 거절(새 세션 미기동).
        let no_lead = obs(2, 0, None);
        let (s, due) = mgr.evaluate(&[no_lead], 10_000);
        assert!(due.is_empty());
        assert_eq!(s["repos"]["/tmp/sample-repo"]["state"], "no_lead");
        assert_eq!(
            mgr.begin_manual_wake("/tmp/sample-repo", None, false).unwrap_err().0,
            "no_lead"
        );

        // 실행 중인 하위 에이전트가 있으면 busy로 거절(force=false).
        let busy = obs(2, 2, Some(("t10", true)));
        let _ = mgr.evaluate(&[busy], 20_000);
        assert_eq!(
            mgr.begin_manual_wake("/tmp/sample-repo", None, false).unwrap_err().0,
            "busy"
        );

        // TODO 0건이면 no_todo로 거절(force=false).
        let done = obs(0, 0, Some(("t10", false)));
        let _ = mgr.evaluate(&[done], 30_000);
        assert_eq!(
            mgr.begin_manual_wake("/tmp/sample-repo", None, false).unwrap_err().0,
            "no_todo"
        );

        // 리드 혼자 작업 중(active=true, sub=0)이라도 수동 깨우기는 허용(lead_solo 메시지)!
        let solo_ready = obs(2, 0, Some(("t10", true)));
        let _ = mgr.evaluate(&[solo_ready], 40_000);
        let pending = mgr
            .begin_manual_wake("/tmp/sample-repo", None, false)
            .expect("manual wake should allow nudging solo working lead");
        assert_eq!(pending.lead_address, "t10");
        assert_eq!(pending.reason, "lead_solo");
        assert!(pending.message.contains("[dgate 병렬 배차 요청]"));
        assert!(pending.message.contains("남은 작업 1"));
        assert!(pending.message.contains("사용자 결정을 기다리며 멈추지 말고"));
        assert!(!pending.message.contains("사용자 확인 대기 중이면"));
        // 인플라이트 중 중복 요청 차단
        assert_eq!(
            mgr.begin_manual_wake("/tmp/sample-repo", None, false).unwrap_err().0,
            "in_flight"
        );
        mgr.finish_wake("/tmp/sample-repo", "t10", "manual", "lead_solo", WakeOutcome::Sent, None, 41_000);
    }

    #[test]
    fn persists_toggles_across_manager_restarts_without_persisting_runtime_counters() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state_path = dir.path().join("state").join("lead-wake.json");

        // 1) 초기 기동: 파일이 없어도 안전하게 빈 상태로 시작
        let mgr1 = WakeManager::with_state_path(WakeConfig::default(), state_path.clone());
        assert_eq!(mgr1.persisted_toggle_counts(), (0, 0));
        assert_eq!(mgr1.state_path(), Some(state_path.as_path()));

        // 2) 두 저장소 토글(ON / OFF) → 원자적 저장 확인 + 런타임 깨우기 상태 시뮬레이션
        let r_on = mgr1.set_enabled("/tmp/sample-repo", true);
        assert_eq!(r_on["enabled"], true);
        assert_eq!(r_on["persisted"], true);
        let r_off = mgr1.set_enabled("/tmp/other-repo", false);
        assert_eq!(r_off["enabled"], false);
        assert_eq!(r_off["persisted"], true);
        assert!(state_path.exists());

        // 임시(.tmp) 파일 잔류 없음 확인
        let leftover_tmp = fs::read_dir(state_path.parent().unwrap())
            .unwrap()
            .flatten()
            .any(|e| e.file_name().to_string_lossy().ends_with(".tmp"));
        assert!(!leftover_tmp, "atomic write should not leave .tmp behind");

        // 런타임 카운터(consecutive_wakes, wake_count) 증가 — 재시작 후 리셋돼야 한다
        let o = obs(2, 0, Some(("t10", false)));
        let _ = mgr1.evaluate(&[o.clone()], 1_000_000);
        let (_, due) = mgr1.evaluate(&[o.clone()], 1_060_000);
        assert_eq!(due.len(), 1);
        mgr1.finish_wake("/tmp/sample-repo", "t10", "auto", "lead_idle", WakeOutcome::Sent, None, 1_061_000);

        // 3) 새 WakeManager 인스턴스로 재시작 시뮬레이션(default_enabled=false)
        let mgr2 = WakeManager::with_state_path(WakeConfig::default(), state_path.clone());
        assert_eq!(mgr2.persisted_toggle_counts(), (1, 1));
        let (summary, due_after_restart) = mgr2.evaluate(&[o.clone()], 2_000_000);
        assert!(due_after_restart.is_empty(), "fresh grace period after restart");
        assert!(summary["state_file"].as_str().unwrap_or("").ends_with("lead-wake.json"));
        let sample = &summary["repos"]["/tmp/sample-repo"];
        assert_eq!(sample["enabled"], true);
        assert_eq!(sample["state"], "grace");
        assert_eq!(sample["consecutive_wakes"], 0);
        assert_eq!(sample["wake_count"], 0);
        // 아직 관측되지 않은 명시적 OFF 저장소도 상태 유지
        assert_eq!(summary["repos"]["/tmp/other-repo"]["enabled"], false);

        // 4) --auto-wake(default_enabled=true) 환경에서도 명시적 OFF 오버라이드가 유지되는지 검증
        let mgr_default_on = WakeManager::with_state_path(
            WakeConfig {
                default_enabled: true,
                ..WakeConfig::default()
            },
            state_path.clone(),
        );
        let mut other_obs = obs(2, 0, Some(("t20", false)));
        other_obs.repo_key = "/tmp/other-repo".to_string();
        other_obs.repo_name = "other-repo".to_string();
        let (s_override, _) = mgr_default_on.evaluate(&[other_obs], 3_000_000);
        assert_eq!(s_override["repos"]["/tmp/other-repo"]["enabled"], false);
        assert_eq!(s_override["repos"]["/tmp/other-repo"]["state"], "paused");

        // 5) ON → OFF 변경 후 재시작 시 OFF로 복원
        let r_flip = mgr2.set_enabled("/tmp/sample-repo", false);
        assert_eq!(r_flip["persisted"], true);
        let mgr3 = WakeManager::with_state_path(WakeConfig::default(), state_path);
        assert_eq!(mgr3.persisted_toggle_counts(), (0, 2));
        let (s3, _) = mgr3.evaluate(&[o], 4_000_000);
        assert_eq!(s3["repos"]["/tmp/sample-repo"]["enabled"], false);
        assert_eq!(s3["repos"]["/tmp/sample-repo"]["state"], "paused");
    }

    #[test]
    fn corrupted_state_file_recovers_safely_and_overwrites_on_next_toggle() {
        let dir = tempfile::tempdir().expect("tempdir");
        let state_path = dir.path().join("lead-wake.json");

        // 깨진 JSON 파일 → 패닉 없이 빈 상태로 기동
        fs::write(&state_path, "{broken json").expect("write corrupt");
        let mgr = WakeManager::with_state_path(WakeConfig::default(), state_path.clone());
        assert_eq!(mgr.persisted_toggle_counts(), (0, 0));

        // 이후 토글 시 정상 JSON으로 덮어쓰기 복구
        let res = mgr.set_enabled("/tmp/sample-repo", true);
        assert_eq!(res["persisted"], true);
        let mgr_reloaded = WakeManager::with_state_path(WakeConfig::default(), state_path.clone());
        assert_eq!(mgr_reloaded.persisted_toggle_counts(), (1, 0));

        // 비불리언 항목이 섞여 있어도 유효 항목만 안전하게 복원
        fs::write(
            &state_path,
            r#"{"version":1,"repos":{"/tmp/sample-repo":true,"bad":"yes","":true}}"#,
        )
        .expect("write mixed");
        let mgr_mixed = WakeManager::with_state_path(WakeConfig::default(), state_path);
        assert_eq!(mgr_mixed.persisted_toggle_counts(), (1, 0));
    }

    #[test]
    fn missing_todo_triggers_auto_and_manual_todo_request_then_resets_when_created() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: true,
            idle_grace_secs: 60,
            solo_grace_secs: 180,
            cooldown_secs: 300,
            max_consecutive: 2,
        });
        let missing = RepoWakeObservation {
            repo_key: "/tmp/no-todo-repo".to_string(),
            repo_name: "no-todo-repo".to_string(),
            source_name: None,
            done: 0,
            total: 0,
            open_samples: Vec::new(),
            active_sub_agents: 0,
            live_lead: Some(LeadCandidate {
                address: "t42".to_string(),
                cli: "antigravity".to_string(),
                active: true,
                blocked: false,
            }),
        };

        // 1) TODO 미등록 + 살아 있는 리드 → missing_todo 유예 진입
        let (s0, due0) = mgr.evaluate(&[missing.clone()], 1_000_000);
        assert!(due0.is_empty());
        assert_eq!(s0["repos"]["/tmp/no-todo-repo"]["state"], "grace");
        assert_eq!(s0["repos"]["/tmp/no-todo-repo"]["trigger_reason"], "missing_todo");
        assert_eq!(s0["repos"]["/tmp/no-todo-repo"]["has_todo"], false);

        // 2) 유예(60s) 경과 → 자동 TODO 작성 요청 발송
        let (s1, due1) = mgr.evaluate(&[missing.clone()], 1_060_000);
        assert_eq!(due1.len(), 1);
        assert_eq!(due1[0].lead_address, "t42");
        assert_eq!(due1[0].reason, "missing_todo");
        assert!(due1[0].message.contains("[dgate 자동 TODO 작성 요청]"));
        assert!(due1[0].message.contains("dg todo-location --repo \"/tmp/no-todo-repo\" --"));
        assert_eq!(s1["repos"]["/tmp/no-todo-repo"]["state"], "waking");
        mgr.finish_wake("/tmp/no-todo-repo", "t42", "auto", "missing_todo", WakeOutcome::Sent, None, 1_061_000);

        // 3) 수동 TODO 작성 요청도 missing_todo로 즉시 발송 가능
        let manual = mgr
            .begin_manual_wake("/tmp/no-todo-repo", None, false)
            .expect("manual wake should allow requesting TODO creation");
        assert_eq!(manual.reason, "missing_todo");
        assert!(manual.message.contains("[dgate TODO 작성 요청]"));
        mgr.finish_wake("/tmp/no-todo-repo", "t42", "manual", "missing_todo", WakeOutcome::Sent, None, 1_062_000);

        // 4) TODO 파일이 생성되면 has_todo=true 전환 + 연속 카운터 리셋
        let mut created = missing;
        created.source_name = Some("TODO.md".to_string());
        created.total = 1;
        let (s2, due2) = mgr.evaluate(&[created], 1_070_000);
        assert!(due2.is_empty());
        assert_eq!(s2["repos"]["/tmp/no-todo-repo"]["has_todo"], true);
        assert_eq!(s2["repos"]["/tmp/no-todo-repo"]["state"], "lead_working");
        assert_eq!(s2["repos"]["/tmp/no-todo-repo"]["consecutive_wakes"], 0);
    }

    #[test]
    fn completed_todo_with_active_lead_or_subagent_triggers_untracked_work_request() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: true,
            idle_grace_secs: 60,
            solo_grace_secs: 180,
            cooldown_secs: 300,
            max_consecutive: 2,
        });
        // 기존 150/150 전부 완료 + 리드 유휴 + 하위 0 → complete (깨우지 않음)
        let idle_done = obs(0, 0, Some(("t66m", false)));
        let (s_done, due_done) = mgr.evaluate(&[idle_done], 1_000_000);
        assert!(due_done.is_empty());
        assert_eq!(s_done["repos"]["/tmp/sample-repo"]["state"], "complete");

        // 기존 150/150 전부 완료(remaining=0)인데 하위 워커 1개가 실행 중(미등록 작업!) → untracked_work 유예 → 자동 요청!
        let active_untracked = obs(0, 1, Some(("t66m", false)));
        let (s0, due0) = mgr.evaluate(&[active_untracked.clone()], 2_000_000);
        assert!(due0.is_empty());
        assert_eq!(s0["repos"]["/tmp/sample-repo"]["state"], "grace");
        assert_eq!(s0["repos"]["/tmp/sample-repo"]["trigger_reason"], "untracked_work");

        let (s1, due1) = mgr.evaluate(&[active_untracked.clone()], 2_060_000);
        assert_eq!(due1.len(), 1);
        assert_eq!(due1[0].lead_address, "t66m");
        assert_eq!(due1[0].reason, "untracked_work");
        assert!(due1[0].message.contains("[dgate 자동 TODO 작성 요청]"));
        assert!(due1[0].message.contains("미등록 작업을 진행 중"));
        assert_eq!(s1["repos"]["/tmp/sample-repo"]["state"], "waking");
        mgr.finish_wake("/tmp/sample-repo", "t66m", "auto", "untracked_work", WakeOutcome::Sent, None, 2_061_000);

        // 수동 TODO 작성 요청도 untracked_work로 허용된다.
        let manual = mgr
            .begin_manual_wake("/tmp/sample-repo", None, false)
            .expect("manual wake should allow requesting TODO for untracked active work");
        assert_eq!(manual.reason, "untracked_work");
        assert!(manual.message.contains("[dgate TODO 작성 요청]"));
        mgr.finish_wake("/tmp/sample-repo", "t66m", "manual", "untracked_work", WakeOutcome::Sent, None, 2_062_000);

        // 새 미완료 TODO 2건이 추가되면 정상 working 상태로 복귀 + consecutive_wakes 리셋
        let tracked = obs(2, 1, Some(("t66m", false)));
        let (s2, due2) = mgr.evaluate(&[tracked], 2_070_000);
        assert!(due2.is_empty());
        assert_eq!(s2["repos"]["/tmp/sample-repo"]["state"], "working");
        assert_eq!(s2["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 0);
    }

    #[test]
    fn wake_status_helpers_and_send_time_parsers_guard_blocked_states() {
        for s in ["blocked", "BLOCKED", " question ", "Permission", "auth", "waiting", "needs_input"] {
            assert!(is_wake_blocked_status(Some(s)), "expected blocked: {s}");
            assert!(!is_wake_active_status(Some(s)), "blocked must not be active: {s}");
        }
        for s in ["working", "RUNNING", " busy "] {
            assert!(!is_wake_blocked_status(Some(s)));
            assert!(is_wake_active_status(Some(s)));
        }
        for s in [None, Some(""), Some("idle"), Some("done"), Some("error"), Some("unknown")] {
            assert!(!is_wake_blocked_status(s));
            assert!(!is_wake_active_status(s));
        }

        // hc get --json: real object shape (working)
        let working_json = r#"{"address":"t4kw","state":"live","status":{"app":"antigravity","state":"working","title":"work"}}"#;
        assert_eq!(parse_hc_get_status(working_json).as_deref(), Some("working"));
        assert_eq!(hc_get_blocked_reason(working_json), None);

        // hc get --json: string status (blocked)
        let str_blocked = r#"{"address":"t1","state":"live","status":"Question"}"#;
        assert_eq!(parse_hc_get_status(str_blocked).as_deref(), Some("Question"));
        assert_eq!(hc_get_blocked_reason(str_blocked).as_deref(), Some("question"));

        // hc get --json: object status with state / kind
        let obj_state_blocked = r#"{"address":"t2","state":"live","status":{"app":"claude","state":"permission"}}"#;
        assert_eq!(hc_get_blocked_reason(obj_state_blocked).as_deref(), Some("permission"));
        let obj_kind_blocked = r#"{"address":"t3","state":"live","status":{"state":"paused","kind":"needs_input"}}"#;
        assert_eq!(hc_get_blocked_reason(obj_kind_blocked).as_deref(), Some("needs_input"));

        // hc send refusal detection (positive dialog markers)
        assert!(is_hc_send_blocked_refusal(r#"{"ok":false,"blocked":true}"#));
        assert!(is_hc_send_blocked_refusal(r#"{"ok":false,"error":"blocked","kind":"permission"}"#));
        assert!(is_hc_send_blocked_refusal(r#"{"error":{"code":"permission_prompt","message":"awaiting user"}}"#));
        assert!(is_hc_send_blocked_refusal(r#"{"reason":"AskQuestion prompt open"}"#));
        assert!(is_hc_send_blocked_refusal("terminal is blocked on permission dialog"));
        assert!(is_hc_send_blocked_refusal("AskQuestion"));
        assert!(is_hc_send_blocked_refusal("refused: auth_required"));
        assert!(is_hc_send_blocked_refusal("program is blocked waiting for auth"));

        // hc send refusal detection (negative — must hit Failed + cooldown/cap, NOT SkippedBlocked)
        assert!(!is_hc_send_blocked_refusal("hc 실행 실패: Permission denied (os error 13)"));
        assert!(!is_hc_send_blocked_refusal("401 unauthorized"));
        assert!(!is_hc_send_blocked_refusal("dialogue"));
        assert!(!is_hc_send_blocked_refusal("questionable"));
        assert!(!is_hc_send_blocked_refusal(r#"{"error":{"code":"permission_denied","message":"EACCES"}}"#));
        assert!(!is_hc_send_blocked_refusal(r#"{"ok":false,"error":"author metadata missing"}"#));
        assert!(!is_hc_send_blocked_refusal(r#"{"ok":false,"error":"terminal not found"}"#));
    }

    #[test]
    fn begin_manual_wake_allows_unblocked_explicit_secondary_lead() {
        let mgr = WakeManager::new(WakeConfig::default());
        let o = RepoWakeObservation {
            repo_key: "/tmp/sample-repo".to_string(),
            repo_name: "sample-repo".to_string(),
            source_name: Some("TODO.md".to_string()),
            done: 1,
            total: 4,
            open_samples: vec!["task 1".to_string()],
            active_sub_agents: 0,
            live_lead: Some(LeadCandidate {
                address: "t10".to_string(),
                cli: "antigravity".to_string(),
                active: false,
                blocked: true,
            }),
        };
        let _ = mgr.evaluate(&[o], 1_000_000);
        // 기본(primary) 리드는 blocked로 거절
        assert_eq!(
            mgr.begin_manual_wake("/tmp/sample-repo", None, true).unwrap_err().0,
            "blocked"
        );
        // 명시적으로 blocked primary 리드를 지정해도 거절
        assert_eq!(
            mgr.begin_manual_wake("/tmp/sample-repo", Some("t10"), true).unwrap_err().0,
            "blocked"
        );
        // 비블록 보조 리드를 명시 지정하면 수동 깨우기 허용
        let secondary = mgr
            .begin_manual_wake("/tmp/sample-repo", Some("t11"), false)
            .expect("explicit unblocked secondary lead should be allowed");
        assert_eq!(secondary.lead_address, "t11");
    }

    #[test]
    fn blocked_lead_skips_all_auto_and_manual_wake_reasons_without_consuming_cap() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: true,
            idle_grace_secs: 60,
            solo_grace_secs: 180,
            cooldown_secs: 300,
            max_consecutive: 2,
        });
        let blocked_lead = |address: &str, active: bool| {
            Some(LeadCandidate {
                address: address.to_string(),
                cli: "antigravity".to_string(),
                active,
                blocked: true,
            })
        };

        // 1) missing_todo
        let missing = RepoWakeObservation {
            repo_key: "/tmp/sample-repo".to_string(),
            repo_name: "sample-repo".to_string(),
            source_name: None,
            done: 0,
            total: 0,
            open_samples: Vec::new(),
            active_sub_agents: 0,
            live_lead: blocked_lead("t10", false),
        };
        assert_eq!(missing.auto_wake_reason(), None);
        let (s_missing, due_missing) = mgr.evaluate(&[missing], 1_000_000);
        assert!(due_missing.is_empty());
        assert_eq!(s_missing["repos"]["/tmp/sample-repo"]["state"], "blocked");
        assert_eq!(s_missing["repos"]["/tmp/sample-repo"]["lead_blocked"], true);
        assert_eq!(
            mgr.begin_manual_wake("/tmp/sample-repo", None, true).unwrap_err().0,
            "blocked"
        );

        // 2) untracked_work
        let untracked = RepoWakeObservation {
            repo_key: "/tmp/sample-repo".to_string(),
            repo_name: "sample-repo".to_string(),
            source_name: Some("TODO.md".to_string()),
            done: 5,
            total: 5,
            open_samples: Vec::new(),
            active_sub_agents: 1,
            live_lead: blocked_lead("t10", false),
        };
        assert_eq!(untracked.auto_wake_reason(), None);
        let (s_untracked, due_untracked) = mgr.evaluate(&[untracked], 2_000_000);
        assert!(due_untracked.is_empty());
        assert_eq!(s_untracked["repos"]["/tmp/sample-repo"]["state"], "blocked");

        // 3) lead_idle
        let idle = RepoWakeObservation {
            repo_key: "/tmp/sample-repo".to_string(),
            repo_name: "sample-repo".to_string(),
            source_name: Some("TODO.md".to_string()),
            done: 1,
            total: 4,
            open_samples: vec!["task".to_string()],
            active_sub_agents: 0,
            live_lead: blocked_lead("t10", false),
        };
        assert_eq!(idle.auto_wake_reason(), None);
        let (s_idle, due_idle) = mgr.evaluate(&[idle], 3_000_000);
        assert!(due_idle.is_empty());
        assert_eq!(s_idle["repos"]["/tmp/sample-repo"]["state"], "blocked");

        // 4) lead_solo
        let solo = RepoWakeObservation {
            repo_key: "/tmp/sample-repo".to_string(),
            repo_name: "sample-repo".to_string(),
            source_name: Some("TODO.md".to_string()),
            done: 1,
            total: 4,
            open_samples: vec!["a".to_string(), "b".to_string()],
            active_sub_agents: 0,
            live_lead: blocked_lead("t10", true),
        };
        assert_eq!(solo.auto_wake_reason(), None);
        let (s_solo, due_solo) = mgr.evaluate(&[solo], 4_000_000);
        assert!(due_solo.is_empty());
        assert_eq!(s_solo["repos"]["/tmp/sample-repo"]["state"], "blocked");
        assert_eq!(s_solo["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 0);
        assert_eq!(s_solo["repos"]["/tmp/sample-repo"]["wake_count"], 0);
    }

    #[test]
    fn finish_wake_skipped_blocked_preserves_prior_wake_fields_and_resets_grace() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: true,
            idle_grace_secs: 60,
            solo_grace_secs: 180,
            cooldown_secs: 300,
            max_consecutive: 3,
        });
        let idle = obs(2, 0, Some(("t10", false)));

        // 1) 정상 1차 발송 완료 → consecutive_wakes=1, wake_count=1, last_wake_* 설정
        let _ = mgr.evaluate(&[idle.clone()], 1_000_000);
        let (_, due1) = mgr.evaluate(&[idle.clone()], 1_060_000);
        assert_eq!(due1.len(), 1);
        assert_eq!(due1[0].attempt, 1);
        mgr.finish_wake(
            "/tmp/sample-repo",
            "t10",
            "auto",
            "lead_idle",
            WakeOutcome::Sent,
            None,
            1_061_000,
        );

        // 2) 쿨다운(300s) + 유예(60s) 경과 후 2차 예약(in_flight=true, attempt=2)
        let _ = mgr.evaluate(&[idle.clone()], 1_361_000);
        let (_, due2) = mgr.evaluate(&[idle.clone()], 1_421_000);
        assert_eq!(due2.len(), 1);
        assert_eq!(due2[0].attempt, 2);

        // 3) 전송 직전 TOCTOU 가드에서 blocked 감지 → SkippedBlocked
        mgr.finish_wake(
            "/tmp/sample-repo",
            "t10",
            "auto",
            "lead_idle",
            WakeOutcome::SkippedBlocked,
            Some("blocked on question".to_string()),
            1_422_000,
        );

        // 기존 last_wake_* 타임스탬프 쌍·consecutive_wakes(1)·wake_count(1)이 그대로 보존되고
        // 스킵 정보는 last_blocked_skip_*에만 별도로 기록되며 새 유예(60s)부터 재시작된다.
        let (s_after, due_immediately) = mgr.evaluate(&[idle.clone()], 1_423_000);
        let repo = &s_after["repos"]["/tmp/sample-repo"];
        assert!(due_immediately.is_empty());
        assert_eq!(repo["state"], "grace");
        assert_eq!(repo["grace_remaining_secs"], 60);
        assert_eq!(repo["consecutive_wakes"], 1);
        assert_eq!(repo["wake_count"], 1);
        assert_eq!(repo["last_wake_ms"], 1_061_000);
        assert_eq!(repo["last_wake_addr"], "t10");
        assert_eq!(repo["last_wake_mode"], "auto");
        assert_eq!(repo["last_wake_reason"], "lead_idle");
        assert_eq!(repo["last_wake_ok"], true);
        assert_eq!(repo["last_wake_error"], Value::Null);
        assert_eq!(repo["last_blocked_skip_ms"], 1_422_000);
        assert_eq!(repo["last_blocked_skip_error"], "blocked on question");

        // 새 유예 60초 경과 시 여전히 attempt=2로 재시도 가능
        let (_, due_retry) = mgr.evaluate(&[idle], 1_483_000);
        assert_eq!(due_retry.len(), 1);
        assert_eq!(due_retry[0].attempt, 2);
    }

    #[test]
    fn cap_resets_when_progress_happens_during_lead_working() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: true,
            idle_grace_secs: 30,
            solo_grace_secs: 30,
            cooldown_secs: 60,
            max_consecutive: 1,
        });
        // 1) remaining=5, lead_solo로 상한 1/1 도달 → capped
        let solo5 = obs(5, 0, Some(("t1cz", true)));
        let _ = mgr.evaluate(&[solo5.clone()], 100_000);
        let (_, due) = mgr.evaluate(&[solo5.clone()], 131_000);
        assert_eq!(due.len(), 1);
        mgr.finish_wake("/tmp/sample-repo", "t1cz", "auto", "lead_solo", WakeOutcome::Sent, None, 132_000);
        let (s_cap, due_cap) = mgr.evaluate(&[solo5], 300_000);
        assert!(due_cap.is_empty());
        assert_eq!(s_cap["repos"]["/tmp/sample-repo"]["state"], "capped");

        // 2) 리드가 작업하며 remaining 5 → 1(lead_working, trigger_reason=None)으로 감소
        //    → consecutive_wakes가 반드시 리셋돼야 한다.
        let mut working1 = obs(1, 0, Some(("t1cz", true)));
        working1.done = 5;
        working1.total = 6;
        let (s_work, due_work) = mgr.evaluate(&[working1], 310_000);
        assert!(due_work.is_empty());
        assert_eq!(s_work["repos"]["/tmp/sample-repo"]["state"], "lead_working");
        assert_eq!(s_work["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 0);

        // 3) 이후 리드가 done(lead_idle)이 되면 capped가 아닌 grace → 정상 재깨우기!
        let mut idle1 = obs(1, 0, Some(("t1cz", false)));
        idle1.done = 5;
        idle1.total = 6;
        let (s_grace, due_grace) = mgr.evaluate(&[idle1.clone()], 320_000);
        assert!(due_grace.is_empty());
        assert_eq!(s_grace["repos"]["/tmp/sample-repo"]["state"], "grace");
        let (_, due_again) = mgr.evaluate(&[idle1], 350_000);
        assert_eq!(due_again.len(), 1);
        assert_eq!(due_again[0].reason, "lead_idle");
    }

    #[test]
    fn cap_resets_on_added_todo_done_growth_or_source_change_but_not_unchanged_state() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: true,
            idle_grace_secs: 30,
            solo_grace_secs: 30,
            cooldown_secs: 60,
            max_consecutive: 1,
        });
        let make_obs = |done: usize, total: usize, source: &str, active: bool| RepoWakeObservation {
            repo_key: "/tmp/sample-repo".to_string(),
            repo_name: "sample-repo".to_string(),
            source_name: Some(source.to_string()),
            done,
            total,
            open_samples: vec!["task".to_string()],
            active_sub_agents: 0,
            live_lead: Some(LeadCandidate {
                address: "t4kw".to_string(),
                cli: "antigravity".to_string(),
                active,
                blocked: false,
            }),
        };

        // 1) 10/15 (remaining=5)로 capped 도달
        let base = make_obs(10, 15, "todo/TODO.md (2026-12-30)", false);
        let _ = mgr.evaluate(&[base.clone()], 100_000);
        let (_, due1) = mgr.evaluate(&[base.clone()], 130_000);
        assert_eq!(due1.len(), 1);
        mgr.finish_wake("/tmp/sample-repo", "t4kw", "auto", "lead_idle", WakeOutcome::Sent, None, 131_000);
        let (s_cap, _) = mgr.evaluate(&[base.clone()], 250_000);
        assert_eq!(s_cap["repos"]["/tmp/sample-repo"]["state"], "capped");

        // 변화 없으면 계속 capped 유지 (폭주 방지)
        let (s_still, due_still) = mgr.evaluate(&[base], 300_000);
        assert!(due_still.is_empty());
        assert_eq!(s_still["repos"]["/tmp/sample-repo"]["state"], "capped");

        // 2) 새 TODO 추가 (remaining 5 → 6): 리셋 + grace 진입
        let added = make_obs(10, 16, "todo/TODO.md (2026-12-30)", false);
        let (s_added, due_added) = mgr.evaluate(&[added.clone()], 310_000);
        assert!(due_added.is_empty());
        assert_eq!(s_added["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 0);
        assert_eq!(s_added["repos"]["/tmp/sample-repo"]["state"], "grace");
        let (_, due2) = mgr.evaluate(&[added.clone()], 340_000);
        assert_eq!(due2.len(), 1);
        mgr.finish_wake("/tmp/sample-repo", "t4kw", "auto", "lead_idle", WakeOutcome::Sent, None, 341_000);
        let (s_cap2, _) = mgr.evaluate(&[added], 420_000);
        assert_eq!(s_cap2["repos"]["/tmp/sample-repo"]["state"], "capped");

        // 3) done 증가 + total 동시 증가 (remaining은 6 그대로): 리셋 + grace 진입
        let net_zero = make_obs(11, 17, "todo/TODO.md (2026-12-30)", false);
        let (s_nz, _) = mgr.evaluate(&[net_zero.clone()], 430_000);
        assert_eq!(s_nz["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 0);
        assert_eq!(s_nz["repos"]["/tmp/sample-repo"]["state"], "grace");
        let (_, due3) = mgr.evaluate(&[net_zero.clone()], 460_000);
        assert_eq!(due3.len(), 1);
        mgr.finish_wake("/tmp/sample-repo", "t4kw", "auto", "lead_idle", WakeOutcome::Sent, None, 461_000);
        let (s_cap3, _) = mgr.evaluate(&[net_zero], 540_000);
        assert_eq!(s_cap3["repos"]["/tmp/sample-repo"]["state"], "capped");

        // 4) TODO 소스/날짜 라벨 변경: 리셋 + grace 진입
        let next_day = make_obs(11, 17, "todo/TODO.md (2026-12-31)", false);
        let (s_day, _) = mgr.evaluate(&[next_day], 550_000);
        assert_eq!(s_day["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 0);
        assert_eq!(s_day["repos"]["/tmp/sample-repo"]["state"], "grace");
    }

    #[test]
    fn blocked_lead_does_not_reset_cap_or_overwrite_last_todo_snapshot() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: true,
            idle_grace_secs: 30,
            solo_grace_secs: 30,
            cooldown_secs: 60,
            max_consecutive: 1,
        });
        let base = obs(5, 0, Some(("t10", false)));
        let _ = mgr.evaluate(&[base.clone()], 100_000);
        let (_, due) = mgr.evaluate(&[base.clone()], 130_000);
        assert_eq!(due.len(), 1);
        mgr.finish_wake("/tmp/sample-repo", "t10", "auto", "lead_idle", WakeOutcome::Sent, None, 131_000);
        let (s_cap, _) = mgr.evaluate(&[base], 250_000);
        assert_eq!(s_cap["repos"]["/tmp/sample-repo"]["state"], "capped");

        // blocked 중에는 remaining 변화가 와도 상태를 보존(reset 안 함)
        let mut blocked_changed = obs(2, 0, Some(("t10", false)));
        blocked_changed.live_lead.as_mut().unwrap().blocked = true;
        let (s_blk, due_blk) = mgr.evaluate(&[blocked_changed], 260_000);
        assert!(due_blk.is_empty());
        assert_eq!(s_blk["repos"]["/tmp/sample-repo"]["state"], "blocked");
        assert_eq!(s_blk["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 1);

        // 블록 해제 시 이전 스냅숏(5)과 현재(2)의 차이를 감지해 정상 리셋!
        let unblocked = obs(2, 0, Some(("t10", false)));
        let (s_unblk, _) = mgr.evaluate(&[unblocked], 270_000);
        assert_eq!(s_unblk["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 0);
        assert_eq!(s_unblk["repos"]["/tmp/sample-repo"]["state"], "grace");
    }
}
