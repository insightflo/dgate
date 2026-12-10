module
prelude
public import Trusted.MirSemantics

@[expose] public section

namespace Spec

open Trusted.MirAst Trusted.MirSemantics

/-- Functional and safety contract for `dgate_invariants::clamp_sublead_cap`
(mirroring `crates/dgate-core/src/suggest_sublead.rs::clamp_cap`).

For every `(has_override : bool, raw : i64)` across the entire 64-bit signed
integer domain (including `i64::MIN` and `i64::MAX`):
- execution is UB-free, panic-free, and always terminates normally;
- the returned `i64` always lies in `[2, 4]`;
- when `has_override = false`, the result is the default cap `2`;
- when `has_override = true`, the result is the exact projection of `raw` onto
  `[2, 4]`. -/
noncomputable def clampSubleadCapContract : FnContract :=
  { safetyPre := fun _ => True
    behaviorPre := fun _ => True
    postReturn := fun q out =>
      match q.args, out.ret with
      | [.bool hasOverride, .scalar raw], .scalar ret =>
        let r := scalarAsInt ret
        let x := scalarAsInt raw
        2 ≤ r ∧ r ≤ 4 ∧
        (hasOverride = false → r = 2) ∧
        (hasOverride = true →
          (x < 2 → r = 2) ∧
          (2 ≤ x ∧ x ≤ 4 → r = x) ∧
          (4 < x → r = 4))
      | _, _ => False
    postUnwind := fun _ _ => False
    effects := EffectMask.totalNormal }

noncomputable def clampSubleadCapEntry : ContractEntry :=
  { identity := "rust-path-v1::clamp_sublead_cap"
    contract := clampSubleadCapContract
    signature := some
      { isUnsafe := false
        params := [.bool, .int .i64 true]
        ret := .int .i64 true }
    requireInhabited := true }

/-- Functional and safety contract for
`dgate_invariants::should_reset_warm_session`
(mirroring `crates/dgate-core/src/session_policy.rs::evaluate_session_policy`).

For every `(consecutive_errors : u64, compacted : bool, session_tasks : u64,
session_turns : u64, max_tasks : u64, max_turns : u64)`:
- execution is UB-free, panic-free, and always terminates normally;
- the returned `bool` is `true` if and only if at least one warm-session reset
  threshold is met (`consecutive_errors ≥ 2`, `compacted = true`,
  `session_tasks ≥ max_tasks`, or `session_turns ≥ max_turns`). -/
noncomputable def shouldResetWarmSessionContract : FnContract :=
  { safetyPre := fun _ => True
    behaviorPre := fun _ => True
    postReturn := fun q out =>
      match q.args, out.ret with
      | [.scalar errs, .bool compacted, .scalar tasks, .scalar turns,
         .scalar maxTasks, .scalar maxTurns], .bool ret =>
        (ret = true) ↔
          (2 ≤ scalarAsInt errs ∨
           compacted = true ∨
           scalarAsInt maxTasks ≤ scalarAsInt tasks ∨
           scalarAsInt maxTurns ≤ scalarAsInt turns)
      | _, _ => False
    postUnwind := fun _ _ => False
    effects := EffectMask.totalNormal }

noncomputable def shouldResetWarmSessionEntry : ContractEntry :=
  { identity := "rust-path-v1::should_reset_warm_session"
    contract := shouldResetWarmSessionContract
    signature := some
      { isUnsafe := false
        params :=
          [ .int .i64 false
          , .bool
          , .int .i64 false
          , .int .i64 false
          , .int .i64 false
          , .int .i64 false ]
        ret := .bool }
    requireInhabited := true }

/-- Crate-level specification bundle binding both kernel contracts by exact
canonical Rust item identity and MIR signature. -/
noncomputable def specs : Specs :=
  ContractSpecs [clampSubleadCapEntry, shouldResetWarmSessionEntry]

end Spec

end
