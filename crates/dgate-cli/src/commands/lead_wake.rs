//! TODO 잔여 + 실행 중 에이전트 없음 감지 시 살아 있는 유휴 리드를 깨우는 상태머신(`dg serve`).
//!
//! 설계 원칙:
//! - **기본 OFF(안전 우선)**: `--auto-wake` 또는 웹 UI 저장소별 토글로 켠 저장소만 자동 깨움.
//! - **살아 있는 유휴 `hc` 리드 전용**: 새 세션을 임의로 기동하지 않는다(중복 세션·과금 방지).
//! - **폭주 차단 3중 가드**: 유예 시간(`idle_grace_secs`, 기본 60s) + 쿨다운(`cooldown_secs`, 기본 300s)
//!   + 연속 깨우기 상한(`max_consecutive`, 기본 3회 — 진전이나 에이전트 기동 시 자동 리셋).
//! - **인플라이트 잠금**: `hc send`가 초안 대기로 길어져도 중복 전송을 막고 폴러 스레드를 막지 않는다.

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use serde_json::{json, Value};

pub const DEFAULT_IDLE_GRACE_SECS: u64 = 60;
pub const DEFAULT_COOLDOWN_SECS: u64 = 300;
pub const DEFAULT_MAX_CONSECUTIVE: u32 = 3;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WakeConfig {
    /// `--auto-wake` 지정 시 모든 관측 저장소에 기본 ON, 미지정 시 기본 OFF.
    pub default_enabled: bool,
    /// TODO 잔여 + 실행 중 에이전트 0 상태가 이 시간(초) 이상 유지돼야 자동 깨움.
    pub idle_grace_secs: u64,
    /// 같은 저장소 연속 자동 깨움 사이 최소 간격(초).
    pub cooldown_secs: u64,
    /// TODO 진전 없이 허용하는 최대 연속 자동 깨움 횟수(초과 시 안전 정지).
    pub max_consecutive: u32,
}

impl Default for WakeConfig {
    fn default() -> Self {
        Self {
            default_enabled: false,
            idle_grace_secs: DEFAULT_IDLE_GRACE_SECS,
            cooldown_secs: DEFAULT_COOLDOWN_SECS,
            max_consecutive: DEFAULT_MAX_CONSECUTIVE,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LeadCandidate {
    pub address: String,
    pub cli: String,
    pub active: bool,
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
    /// 이 저장소(또는 이 저장소 리드 산하)에서 현재 실행 중인 에이전트 수(리드·워커·검증·자문·서브리드).
    pub active_agents: usize,
    /// 깨울 수 있는 살아 있는 유휴 `hc` 리드(비활성 + `pid:` 아님).
    pub idle_lead: Option<LeadCandidate>,
    /// 살아 있는 `hc` 리드 존재 여부(작업 중 포함).
    pub any_lead_exists: bool,
}

impl RepoWakeObservation {
    pub fn remaining(&self) -> usize {
        self.total.saturating_sub(self.done)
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
    last_wake_ok: Option<bool>,
    last_wake_error: Option<String>,
    consecutive_wakes: u32,
    last_remaining: Option<usize>,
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
    inner: Mutex<Inner>,
}

impl WakeManager {
    pub fn new(config: WakeConfig) -> Self {
        Self {
            config,
            inner: Mutex::new(Inner::default()),
        }
    }

    pub fn config(&self) -> &WakeConfig {
        &self.config
    }

    /// 저장소별 자동 깨우기 토글. 다시 켜면 연속 상한·이전 오류·유예 타이머를 깔끔히 초기화한다.
    pub fn set_enabled(&self, repo_key: &str, enabled: bool) -> Value {
        let Ok(mut inner) = self.inner.lock() else {
            return json!({"repo": repo_key, "enabled": enabled});
        };
        let st = inner.states.entry(repo_key.to_string()).or_default();
        st.enabled = Some(enabled);
        st.idle_since_ms = None;
        if enabled {
            st.consecutive_wakes = 0;
            st.last_wake_error = None;
        }
        json!({
            "repo": repo_key,
            "enabled": enabled,
            "consecutive_wakes": st.consecutive_wakes,
            "max_consecutive": self.config.max_consecutive,
        })
    }

    /// 스냅숏 관측 결과를 평가해 대시보드 표시용 JSON과 즉시 발송할 자동 깨움 목록을 반환한다.
    pub fn evaluate(
        &self,
        observations: &[RepoWakeObservation],
        now_ms: i64,
    ) -> (Value, Vec<PendingWake>) {
        let Ok(mut inner) = self.inner.lock() else {
            return (json!({"default_enabled": self.config.default_enabled, "repos": {}}), Vec::new());
        };
        let grace_ms = (self.config.idle_grace_secs as i64).saturating_mul(1000);
        let cooldown_ms = (self.config.cooldown_secs as i64).saturating_mul(1000);

        let mut repos_json: BTreeMap<String, Value> = BTreeMap::new();
        let mut due: Vec<PendingWake> = Vec::new();

        for obs in observations {
            inner.observations.insert(obs.repo_key.clone(), obs.clone());
            let st = inner.states.entry(obs.repo_key.clone()).or_default();
            let remaining = obs.remaining();
            let enabled = st.enabled.unwrap_or(self.config.default_enabled);

            let mut grace_rem_secs = 0u64;
            let mut cooldown_rem_secs = 0u64;

            let state_label = if remaining == 0 {
                st.idle_since_ms = None;
                st.consecutive_wakes = 0;
                st.last_remaining = Some(0);
                "complete"
            } else if obs.active_agents > 0 {
                st.idle_since_ms = None;
                st.consecutive_wakes = 0;
                st.last_remaining = Some(remaining);
                "working"
            } else if let Some(ref lead) = obs.idle_lead {
                // TODO 개수가 줄었으면 진전이 있었으므로 연속 깨움 카운터를 리셋한다.
                if st.last_remaining.is_some_and(|prev| remaining < prev) {
                    st.consecutive_wakes = 0;
                }
                st.last_remaining = Some(remaining);
                let idle_since = *st.idle_since_ms.get_or_insert(now_ms);
                let idle_elapsed = now_ms.saturating_sub(idle_since);

                if st.in_flight {
                    "waking"
                } else if !enabled {
                    "paused"
                } else if st.consecutive_wakes >= self.config.max_consecutive {
                    "capped"
                } else if let Some(last_ms) = st.last_wake_ms {
                    let cd_elapsed = now_ms.saturating_sub(last_ms);
                    if cd_elapsed < cooldown_ms {
                        cooldown_rem_secs = ((cooldown_ms - cd_elapsed + 999) / 1000).max(1) as u64;
                        "cooldown"
                    } else if idle_elapsed < grace_ms {
                        grace_rem_secs = ((grace_ms - idle_elapsed + 999) / 1000).max(1) as u64;
                        "grace"
                    } else {
                        st.in_flight = true;
                        due.push(PendingWake {
                            repo_key: obs.repo_key.clone(),
                            repo_name: obs.repo_name.clone(),
                            lead_address: lead.address.clone(),
                            message: build_wake_message(obs, "auto"),
                            remaining,
                            mode: "auto",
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
                        message: build_wake_message(obs, "auto"),
                        remaining,
                        mode: "auto",
                        attempt: st.consecutive_wakes + 1,
                        max_consecutive: self.config.max_consecutive,
                    });
                    "waking"
                }
            } else {
                st.idle_since_ms = None;
                if obs.any_lead_exists {
                    "working"
                } else {
                    "no_lead"
                }
            };

            let lead_address = obs.idle_lead.as_ref().map(|l| l.address.clone());
            let lead_cli = obs.idle_lead.as_ref().map(|l| l.cli.clone());
            repos_json.insert(
                obs.repo_key.clone(),
                json!({
                    "repo": obs.repo_name,
                    "enabled": enabled,
                    "state": state_label,
                    "remaining": remaining,
                    "done": obs.done,
                    "total": obs.total,
                    "active_agents": obs.active_agents,
                    "lead_address": lead_address,
                    "lead_cli": lead_cli,
                    "any_lead_exists": obs.any_lead_exists,
                    "grace_remaining_secs": grace_rem_secs,
                    "cooldown_remaining_secs": cooldown_rem_secs,
                    "consecutive_wakes": st.consecutive_wakes,
                    "max_consecutive": self.config.max_consecutive,
                    "wake_count": st.wake_count,
                    "last_wake_ms": st.last_wake_ms,
                    "last_wake_at": st.last_wake_ms.map(format_hms_kst),
                    "last_wake_addr": st.last_wake_addr,
                    "last_wake_mode": st.last_wake_mode,
                    "last_wake_ok": st.last_wake_ok,
                    "last_wake_error": st.last_wake_error,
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
                        "remaining": 0,
                        "done": 0,
                        "total": 0,
                        "active_agents": 0,
                        "lead_address": Value::Null,
                        "lead_cli": Value::Null,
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
                        "last_wake_ok": st.last_wake_ok,
                        "last_wake_error": st.last_wake_error,
                    }),
                );
            }
        }

        let summary = json!({
            "default_enabled": self.config.default_enabled,
            "idle_grace_secs": self.config.idle_grace_secs,
            "cooldown_secs": self.config.cooldown_secs,
            "max_consecutive": self.config.max_consecutive,
            "repos": repos_json,
        });
        (summary, due)
    }

    /// 수동 '리드 깨우기' 요청을 검증·예약한다(`in_flight = true`).
    /// 살아 있는 유휴 리드가 없거나(새 세션 미기동) 이미 에이전트가 실행 중이면 거절한다.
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
        let remaining = obs.remaining();
        if remaining == 0 && !force {
            return Err(("no_todo", "미완료 TODO 항목이 없습니다.".to_string()));
        }
        if obs.active_agents > 0 && !force {
            return Err((
                "busy",
                format!(
                    "현재 실행 중인 에이전트가 {}개 있어 깨우지 않았습니다.",
                    obs.active_agents
                ),
            ));
        }
        let target_addr = match explicit_addr.map(str::trim).filter(|s| !s.is_empty()) {
            Some(addr) => addr.to_string(),
            None => match obs.idle_lead.as_ref() {
                Some(lead) => lead.address.clone(),
                None if obs.any_lead_exists => {
                    return Err((
                        "busy",
                        "리드 세션이 현재 작업 중입니다.".to_string(),
                    ));
                }
                None => {
                    return Err((
                        "no_lead",
                        "이 저장소에 살아 있는 리드 세션(hc)이 없습니다. 새 세션은 자동 기동하지 않습니다."
                            .to_string(),
                    ));
                }
            },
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
            message: build_wake_message(&obs, "manual"),
            remaining,
            mode: "manual",
            attempt: 1,
            max_consecutive: self.config.max_consecutive,
        })
    }

    /// `hc send` 실행 완료 후 상태를 갱신하고 `in_flight` 잠금을 해제한다.
    pub fn finish_wake(
        &self,
        repo_key: &str,
        addr: &str,
        mode: &'static str,
        ok: bool,
        error: Option<String>,
        now_ms: i64,
    ) {
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let st = inner.states.entry(repo_key.to_string()).or_default();
        st.in_flight = false;
        st.last_wake_ms = Some(now_ms);
        st.last_wake_addr = Some(addr.to_string());
        st.last_wake_mode = Some(mode);
        st.last_wake_ok = Some(ok);
        st.last_wake_error = error;
        st.idle_since_ms = None;
        if ok {
            st.wake_count = st.wake_count.saturating_add(1);
        }
        if mode == "auto" {
            st.consecutive_wakes = st.consecutive_wakes.saturating_add(1);
        } else {
            st.consecutive_wakes = 0;
        }
    }
}

/// 리드 터미널(`hc send`)로 전달할 간결한 깨우기 메시지.
pub fn build_wake_message(obs: &RepoWakeObservation, mode: &str) -> String {
    let tag = if mode == "auto" {
        "[dgate 자동 깨우기]"
    } else {
        "[dgate 리드 깨우기]"
    };
    let src = obs
        .source_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .map(|s| format!(" ({s})"))
        .unwrap_or_default();
    let mut lines = vec![format!(
        "{tag} {}에 미완료 TODO {}건{}이 남아 있고 현재 실행 중인 에이전트가 없습니다.",
        obs.repo_name,
        obs.remaining(),
        src
    )];
    if !obs.open_samples.is_empty() {
        lines.push("남은 항목(상위):".to_string());
        for item in obs.open_samples.iter().take(5) {
            let trimmed = item.trim();
            if !trimmed.is_empty() {
                lines.push(format!("- {trimmed}"));
            }
        }
    }
    lines.push(
        "현재 상태를 확인하고 다음 미완료 TODO를 진행해 주세요. (이미 보류·사용자 확인 대기 중이면 임의 진행하지 말고 사유만 보고해 주세요.)"
            .to_string(),
    );
    lines.join("\n")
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
        active_agents: usize,
        idle_lead: Option<&str>,
        any_lead_exists: bool,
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
            active_agents,
            idle_lead: idle_lead.map(|a| LeadCandidate {
                address: a.to_string(),
                cli: "pi".to_string(),
                active: false,
            }),
            any_lead_exists,
        }
    }

    #[test]
    fn disabled_by_default_reports_paused_without_firing() {
        let mgr = WakeManager::new(WakeConfig::default());
        let o = obs(3, 0, Some("t10"), true);
        let (summary, due) = mgr.evaluate(&[o.clone()], 1_000_000);
        assert!(due.is_empty());
        assert_eq!(summary["repos"]["/tmp/sample-repo"]["state"], "paused");
        assert_eq!(summary["repos"]["/tmp/sample-repo"]["enabled"], false);
        // 유예 시간이 아무리 지나도 OFF 상태면 자동 발송되지 않는다.
        let (_, due2) = mgr.evaluate(&[o], 1_500_000);
        assert!(due2.is_empty());
    }

    #[test]
    fn auto_wake_waits_grace_fires_once_then_cooldown_and_caps() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: false,
            idle_grace_secs: 60,
            cooldown_secs: 300,
            max_consecutive: 2,
        });
        mgr.set_enabled("/tmp/sample-repo", true);
        let o = obs(2, 0, Some("t10"), true);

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
        assert_eq!(due2[0].attempt, 1);
        assert_eq!(s2["repos"]["/tmp/sample-repo"]["state"], "waking");

        // 인플라이트 중 중복 발송 차단
        let (s_inflight, due_inflight) = mgr.evaluate(&[o.clone()], 1_065_000);
        assert!(due_inflight.is_empty());
        assert_eq!(s_inflight["repos"]["/tmp/sample-repo"]["state"], "waking");

        // 전송 완료 → 쿨다운 진입(300s)
        mgr.finish_wake("/tmp/sample-repo", "t10", "auto", true, None, 1_066_000);
        let (s3, due3) = mgr.evaluate(&[o.clone()], 1_100_000);
        assert!(due3.is_empty());
        assert_eq!(s3["repos"]["/tmp/sample-repo"]["state"], "cooldown");
        assert_eq!(s3["repos"]["/tmp/sample-repo"]["wake_count"], 1);
        assert_eq!(s3["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 1);

        // 쿨다운 경과(300s) + 유예 경과(60s) 후 2차 자동 깨움
        let (_, due4) = mgr.evaluate(&[o.clone()], 1_400_000);
        assert_eq!(due4.len(), 1);
        assert_eq!(due4[0].attempt, 2);
        mgr.finish_wake("/tmp/sample-repo", "t10", "auto", true, None, 1_401_000);

        // max_consecutive(2) 도달 → 이후 진전 없으면 capped로 안전 정지
        let (s5, due5) = mgr.evaluate(&[o], 2_000_000);
        assert!(due5.is_empty());
        assert_eq!(s5["repos"]["/tmp/sample-repo"]["state"], "capped");
    }

    #[test]
    fn active_agents_or_todo_progress_resets_cap_and_grace() {
        let mgr = WakeManager::new(WakeConfig {
            default_enabled: true,
            idle_grace_secs: 30,
            cooldown_secs: 60,
            max_consecutive: 1,
        });
        let idle = obs(3, 0, Some("t10"), true);
        let _ = mgr.evaluate(&[idle.clone()], 100_000);
        let (_, due) = mgr.evaluate(&[idle.clone()], 131_000);
        assert_eq!(due.len(), 1);
        mgr.finish_wake("/tmp/sample-repo", "t10", "auto", true, None, 132_000);
        // 상한 1회 도달 → capped
        let (s_cap, due_cap) = mgr.evaluate(&[idle.clone()], 300_000);
        assert!(due_cap.is_empty());
        assert_eq!(s_cap["repos"]["/tmp/sample-repo"]["state"], "capped");

        // 에이전트가 동작 시작 → working + consecutive_wakes 리셋
        let busy = obs(3, 1, None, true);
        let (s_work, _) = mgr.evaluate(&[busy], 310_000);
        assert_eq!(s_work["repos"]["/tmp/sample-repo"]["state"], "working");
        assert_eq!(s_work["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 0);

        // TODO가 3 → 2로 줄었을 때도 cap 리셋
        let _ = mgr.evaluate(&[idle.clone()], 400_000);
        let (_, due2) = mgr.evaluate(&[idle.clone()], 431_000);
        assert_eq!(due2.len(), 1);
        mgr.finish_wake("/tmp/sample-repo", "t10", "auto", true, None, 432_000);
        let progressed = obs(2, 0, Some("t10"), true);
        let (s_prog, _) = mgr.evaluate(&[progressed], 500_000);
        assert_eq!(s_prog["repos"]["/tmp/sample-repo"]["consecutive_wakes"], 0);
    }

    #[test]
    fn no_live_lead_and_manual_wake_guards() {
        let mgr = WakeManager::new(WakeConfig::default());
        // 살아 있는 리드가 없으면 no_lead + 수동 깨우기도 거절(새 세션 미기동).
        let no_lead = obs(2, 0, None, false);
        let (s, due) = mgr.evaluate(&[no_lead], 10_000);
        assert!(due.is_empty());
        assert_eq!(s["repos"]["/tmp/sample-repo"]["state"], "no_lead");
        assert_eq!(
            mgr.begin_manual_wake("/tmp/sample-repo", None, false).unwrap_err().0,
            "no_lead"
        );

        // 실행 중인 에이전트가 있으면 busy로 거절(force=false).
        let busy = obs(2, 2, Some("t10"), true);
        let _ = mgr.evaluate(&[busy], 20_000);
        assert_eq!(
            mgr.begin_manual_wake("/tmp/sample-repo", None, false).unwrap_err().0,
            "busy"
        );

        // TODO 0건이면 no_todo로 거절(force=false).
        let done = obs(0, 0, Some("t10"), true);
        let _ = mgr.evaluate(&[done], 30_000);
        assert_eq!(
            mgr.begin_manual_wake("/tmp/sample-repo", None, false).unwrap_err().0,
            "no_todo"
        );

        // 유휴 리드 + 미완료 TODO → 수동 깨우기 예약 성공 + 메시지 내용 확인.
        let ready = obs(2, 0, Some("t10"), true);
        let _ = mgr.evaluate(&[ready], 40_000);
        let pending = mgr
            .begin_manual_wake("/tmp/sample-repo", None, false)
            .expect("manual wake should proceed");
        assert_eq!(pending.lead_address, "t10");
        assert!(pending.message.contains("[dgate 리드 깨우기]"));
        assert!(pending.message.contains("남은 작업 1"));
        assert!(pending.message.contains("사용자 확인 대기 중이면"));
        // 인플라이트 중 중복 요청 차단
        assert_eq!(
            mgr.begin_manual_wake("/tmp/sample-repo", None, false).unwrap_err().0,
            "in_flight"
        );
        mgr.finish_wake("/tmp/sample-repo", "t10", "manual", true, None, 41_000);
    }
}
