//! Zero-dependency scalar invariant kernels extracted from `crates/dgate-core`
//! for formal verification with Google Anneal (`cargo anneal verify`, Profile v1).
//!
//! Each function mirrors an exact policy boundary in `dgate-core` without
//! external crate dependencies or returning helper calls so Anneal can capture
//! and formally prove total correctness (UB-freedom, termination, and
//! mathematical postconditions) over the entire machine-integer domain in Lean 4.

/// Mirrors `crates/dgate-core/src/suggest_sublead.rs` (`clamp_cap`, lines 40-45).
///
/// Clamps an optional maximum concurrent sublead cap into `[2, 4]`:
/// - When `has_override == false` (`None`), returns the default cap `2`.
/// - When `has_override == true` (`Some(raw)`), clamps `raw` into `2..=4`.
///
/// Formally proven invariant (for all `has_override: bool`, `raw: i64`):
/// - Total termination & UB-freedom (including `i64::MIN` and `i64::MAX`).
/// - Output always lies in `[2, 4]`.
/// - Exact projection onto `[2, 4]` when overridden, and `2` when absent.
pub fn clamp_sublead_cap(has_override: bool, raw: i64) -> i64 {
    if !has_override {
        2
    } else if raw < 2 {
        2
    } else if raw > 4 {
        4
    } else {
        raw
    }
}

/// Mirrors `crates/dgate-core/src/session_policy.rs` (`evaluate_session_policy`,
/// dynamic reset lines 109-134).
///
/// Returns `true` iff any warm-session reset threshold has been crossed:
/// - `consecutive_errors >= 2` (context contamination cutoff)
/// - `compacted == true` (prompt cache prefix invalidated)
/// - `session_tasks >= max_tasks` (preemptive task ceiling)
/// - `session_turns >= max_turns` (preemptive turn ceiling)
///
/// Formally proven invariant (for all 64-bit unsigned inputs and `compacted: bool`):
/// - Total termination & UB-freedom.
/// - Returns `true` iff at least one reset threshold condition holds.
pub fn should_reset_warm_session(
    consecutive_errors: u64,
    compacted: bool,
    session_tasks: u64,
    session_turns: u64,
    max_tasks: u64,
    max_turns: u64,
) -> bool {
    consecutive_errors >= 2
        || compacted
        || session_tasks >= max_tasks
        || session_turns >= max_turns
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clamp_sublead_cap_matches_dgate_core_bounds() {
        // Mirrors suggest_sublead::clamp_cap(raw: Option<i64>) -> i64
        let core_ref = |opt: Option<i64>| match opt {
            Some(v) => v.clamp(2, 4),
            None => 2,
        };

        assert_eq!(clamp_sublead_cap(false, i64::MIN), core_ref(None));
        assert_eq!(clamp_sublead_cap(false, 4), core_ref(None));
        assert_eq!(clamp_sublead_cap(false, i64::MAX), core_ref(None));

        for sample in [i64::MIN, -100, -1, 0, 1, 2, 3, 4, 5, 100, i64::MAX] {
            let out = clamp_sublead_cap(true, sample);
            assert_eq!(out, core_ref(Some(sample)));
            assert!((2..=4).contains(&out));
        }
    }

    #[test]
    fn should_reset_warm_session_matches_session_policy_thresholds() {
        // Below all thresholds -> false
        assert!(!should_reset_warm_session(0, false, 0, 0, 5, 35));
        assert!(!should_reset_warm_session(1, false, 4, 34, 5, 35));
        // Each reset line independently triggers true
        assert!(should_reset_warm_session(2, false, 0, 0, 5, 35));
        assert!(should_reset_warm_session(u64::MAX, false, 0, 0, 5, 35));
        assert!(should_reset_warm_session(0, true, 0, 0, 5, 35));
        assert!(should_reset_warm_session(0, false, 5, 0, 5, 35));
        assert!(should_reset_warm_session(0, false, 0, 35, 5, 35));
        assert!(should_reset_warm_session(0, false, 0, 0, 0, 35));
    }
}
