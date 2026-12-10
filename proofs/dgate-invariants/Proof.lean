module
prelude
public import Expected
import Init.Data.Int.Order
import Anneal.InitLemmas
import Anneal.MirWp

namespace Proof

open Trusted.MirAst Trusted.MirSemantics Anneal.InitLemmas Anneal.MirWp

/-! ## Generic Step-Chain, Scalar-Copy, and Contract-Discharge Helpers -/

private noncomputable def stepN (body : Body) : Nat → State → Option State
  | 0, s => some s
  | n + 1, s =>
    match evalStep (bodyProg body) 0 s with
    | .step s' => stepN body n s'
    | _ => none

private theorem reach_of_stepN {body : Body} :
    ∀ {n : Nat} {s s' : State}, stepN body n s = some s' → Reach body s s'
  | 0, _, _, h => by
    injection h with hEq
    subst hEq
    exact .refl
  | n + 1, s, s', h => by
    unfold stepN at h
    cases hEv : evalStep (bodyProg body) 0 s with
    | step s1 =>
      rw [hEv] at h
      exact reach_prepend hEv (reach_of_stepN h)
    | done _ => rw [hEv] at h; cases h
    | fault _ => rw [hEv] at h; cases h

private theorem reach_trans {body : Body} {s₁ s₂ s₃ : State}
    (h12 : Reach body s₁ s₂) (h23 : Reach body s₂ s₃) :
    Reach body s₁ s₃ := by
  induction h12 with
  | refl => exact h23
  | next _ hStep ih => exact ih (reach_prepend hStep h23)

private theorem reach_one {body : Body} {s₁ s₂ : State}
    (h : evalStep (bodyProg body) 0 s₁ = .step s₂) :
    Reach body s₁ s₂ :=
  reach_prepend h .refl

private theorem step_scalar_assign_i64 {body : Body} {sign : Bool}
    {bits : BitVec 128} (hTrunc : truncateBits .i64 bits = bits)
    {bIdx sIdx dst : Nat} {locals locals' : List LocalSlot} {rval : Rvalue}
    (hBb : ∃ bb,
      Trusted.MirSemantics.getElem? body.basicBlocks bIdx = some bb ∧
      Trusted.MirSemantics.getElem? bb.statements sIdx =
        some (.assign ⟨dst, []⟩ rval))
    (hDstTy : Trusted.MirSemantics.getElem? body.locals dst =
      some (.int .i64 sign))
    (hRval : evalRvalue body.locals locals entryMemory (.int .i64 sign) rval =
      .ok (.scalar ⟨.i64, sign, bits⟩, locals, entryMemory))
    (hSlot : ∃ old,
      Trusted.MirSemantics.getElem? locals dst = some (.immediate old))
    (hSet :
      setElem? locals dst (.immediate (some (.scalar ⟨.i64, sign, bits⟩))) =
        some locals') :
    evalStep (bodyProg body) 0 (mkState bIdx sIdx locals) =
      .step (mkState bIdx (sIdx + 1) locals') := by
  let ⟨bb, hBbEq, hStmtEq⟩ := hBb
  let ⟨old, hSlotEq⟩ := hSlot
  unfold evalStep activeFrameBody bodyProg mkState
  dsimp only [attachCallers]
  rw [show Trusted.MirSemantics.getElem? [body] 0 = some body from rfl]
  dsimp only
  rw [hBbEq]
  dsimp only
  rw [hStmtEq]
  dsimp only
  unfold evalStatement
  dsimp only
  rw [hDstTy]
  dsimp only
  rw [hRval]
  dsimp only
  unfold writePlace
  have hChk :
      (!checkVal (.scalar ⟨.i64, sign, bits⟩) (.int .i64 sign)) = false := by
    rw [checkVal_int_iff.mpr ⟨bits, rfl, hTrunc⟩]
    rfl
  rw [ite_bool_false hChk]
  rw [hSlotEq]
  dsimp only
  rw [hSet]
  rfl

private theorem totalNormal_of_executes {p : Program} {defId : DefId}
    {body : Body} {args : List Val} {retVal : Val}
    (hBody : Trusted.MirSemantics.getElem? p.bodies defId = some body)
    (hAdm : BodyStaticAdmitted p body = true)
    (hValid : ValidEntryArgs body args)
    (hExec :
      Executes body
        (mkState 0 0 (initLocalsLoop body args 0 body.locals)) retVal)
    (hNoCall : bodyHasAnyCall body = false := by rfl) :
    WellFormed (entryProgForBody p defId) { args := args } ∧
    (¬ Diverges (entryProgForBody p defId) { args := args }) ∧
    (∀ out : TerminalOut,
      Behavior (entryProgForBody p defId) { args := args } out →
      out = .returned ⟨retVal, ⟨[]⟩⟩) := by
  let ⟨fuel, hRuns⟩ := executes_iff_wpState.mp hExec
  have hExecEntry :
      execProg (entryProgForBody p defId) fuel { args := args }
        (fun out => out = .returned ⟨retVal, ⟨[]⟩⟩) := by
    unfold execProg
    rw [initState_entryProgForBody hBody hAdm hValid]
    exact execOutcomeState_entryProg_of_noFault hBody
      (isSingleFrame0_mkState 0 0 _) hRuns hNoCall
  have ⟨hSat, hNDiv, _, _, _⟩ :=
    wellFormed_and_spec_of_wp (entryProgForBody p defId) { args := args } fuel
      (fun out => out = .returned ⟨retVal, ⟨[]⟩⟩)
      (wpProg_of_execProg hExecEntry)
  exact ⟨hSat.1, hNDiv, hSat.2⟩

/-! ## Concrete Literal Scalar Decoding Lemmas -/

private theorem bv128_ofNat_toNat_small {n : Nat} (hn : n < Nat.pow 2 128) :
    (BitVec.ofNat 128 n).toNat = n :=
  bv_toNat_ofNat_of_lt hn

private theorem decodeScalar_i64_lit2 :
    decodeScalar ⟨.i64, true, BitVec.ofNat 128 2⟩ = (2 : Int) := by
  have hToNat : (BitVec.ofNat 128 2).toNat = 2 :=
    bv128_ofNat_toNat_small (by decide)
  have hLt : (BitVec.ofNat 128 2).toNat < intWidthHalfModulus .i64 := by
    rw [hToNat]; decide
  rw [decodeScalar_signed_of_lt_half hLt, hToNat]
  rfl

private theorem decodeScalar_i64_trunc_lit2 :
    decodeScalar ⟨.i64, true, truncateBits .i64 (BitVec.ofNat 128 2)⟩ =
      (2 : Int) := by
  have hToNat : (BitVec.ofNat 128 2).toNat = 2 :=
    bv128_ofNat_toNat_small (by decide)
  have hLt : (BitVec.ofNat 128 2).toNat < intWidthModulus .i64 := by
    rw [hToNat]; decide
  rw [truncateBits_of_toNat_lt hLt]
  exact decodeScalar_i64_lit2

private theorem decodeScalar_i64_lit4 :
    decodeScalar ⟨.i64, true, BitVec.ofNat 128 4⟩ = (4 : Int) := by
  have hToNat : (BitVec.ofNat 128 4).toNat = 4 :=
    bv128_ofNat_toNat_small (by decide)
  have hLt : (BitVec.ofNat 128 4).toNat < intWidthHalfModulus .i64 := by
    rw [hToNat]; decide
  rw [decodeScalar_signed_of_lt_half hLt, hToNat]
  rfl

private theorem decodeScalar_i64_trunc_lit4 :
    decodeScalar ⟨.i64, true, truncateBits .i64 (BitVec.ofNat 128 4)⟩ =
      (4 : Int) := by
  have hToNat : (BitVec.ofNat 128 4).toNat = 4 :=
    bv128_ofNat_toNat_small (by decide)
  have hLt : (BitVec.ofNat 128 4).toNat < intWidthModulus .i64 := by
    rw [hToNat]; decide
  rw [truncateBits_of_toNat_lt hLt]
  exact decodeScalar_i64_lit4

private theorem decodeScalar_u64_lit2 :
    decodeScalar ⟨.i64, false, BitVec.ofNat 128 2⟩ = (2 : Int) := by
  have hToNat : (BitVec.ofNat 128 2).toNat = 2 :=
    bv128_ofNat_toNat_small (by decide)
  have hLt : (BitVec.ofNat 128 2).toNat < intWidthModulus .i64 := by
    rw [hToNat]; decide
  rw [decodeScalar_unsigned_of_lt hLt, hToNat]
  rfl

private theorem decodeScalar_u64_trunc_lit2 :
    decodeScalar ⟨.i64, false, truncateBits .i64 (BitVec.ofNat 128 2)⟩ =
      (2 : Int) := by
  have hToNat : (BitVec.ofNat 128 2).toNat = 2 :=
    bv128_ofNat_toNat_small (by decide)
  have hLt : (BitVec.ofNat 128 2).toNat < intWidthModulus .i64 := by
    rw [hToNat]; decide
  rw [truncateBits_of_toNat_lt hLt]
  exact decodeScalar_u64_lit2

/-! ## Proof 1: `dgate_invariants::clamp_sublead_cap` (`Captured.body_0`) -/

private theorem clamp_valid_args_inv {args : List Val}
    (hValid : ValidEntryArgs Captured.body_0 args) :
    ∃ (hasOverride : Bool) (raw : BitVec 128),
      args = [.bool hasOverride, .scalar ⟨.i64, true, raw⟩] ∧
      truncateBits .i64 raw = raw := by
  dsimp only [ValidEntryArgs] at hValid
  have ⟨v1, rest1, hEq1, hChk1, hRest1⟩ := checkArgsMatch_cons_iff.mp hValid
  have ⟨b, hb⟩ := checkVal_bool_iff.mp hChk1
  have ⟨v2, rest2, hEq2, hChk2, hRest2⟩ := checkArgsMatch_cons_iff.mp hRest1
  have ⟨raw, hraw, hTrunc⟩ := checkVal_int_iff.mp hChk2
  have hNil := checkArgsMatch_nil_iff.mp hRest2
  subst hEq1; subst hb; subst hEq2; subst hraw; subst hNil
  exact ⟨b, raw, rfl, hTrunc⟩

private theorem clamp_executes_spec (hasOverride : Bool) (raw : BitVec 128)
    (hTrunc : truncateBits .i64 raw = raw) :
    let args : List Val := [.bool hasOverride, .scalar ⟨.i64, true, raw⟩]
    ∃ ret : ScalarVal,
      Executes Captured.body_0
        (mkState 0 0 (initLocalsLoop Captured.body_0 args 0 Captured.body_0.locals))
        (.scalar ret) ∧
      Spec.clampSubleadCapContract.postReturn { args := args }
        ⟨.scalar ret, ⟨[]⟩⟩ := by
  cases hasOverride with
  | false =>
    refine ⟨⟨.i64, true, BitVec.ofNat 128 2⟩, run_executes (fuel := 7) rfl, ?_⟩
    dsimp only [Spec.clampSubleadCapContract, scalarAsInt]
    rw [decodeScalar_i64_lit2]
    exact ⟨by decide, by decide, fun _ => rfl, fun h => by cases h⟩
  | true =>
    let x : Int := decodeScalar ⟨.i64, true, raw⟩
    let c1 : Bool :=
      decide (x < decodeScalar ⟨.i64, true, truncateBits .i64 (BitVec.ofNat 128 2)⟩)
    let sStart : State :=
      mkState 0 0
        (initLocalsLoop Captured.body_0
          [.bool true, .scalar ⟨.i64, true, raw⟩] 0 Captured.body_0.locals)
    let sBb2s2 : State :=
      mkState 2 2
        [ .immediate none
        , .immediate (some (.bool true))
        , .immediate (some (.scalar ⟨.i64, true, raw⟩))
        , .immediate none
        , .immediate none
        , .immediate none
        , .dead
        , .dead ]
    let sBb2s3 : State :=
      mkState 2 3
        [ .immediate none
        , .immediate (some (.bool true))
        , .immediate (some (.scalar ⟨.i64, true, raw⟩))
        , .immediate none
        , .immediate none
        , .immediate (some (.scalar ⟨.i64, true, raw⟩))
        , .dead
        , .dead ]
    let sBb2Term : State :=
      mkState 2 4
        [ .immediate none
        , .immediate (some (.bool true))
        , .immediate (some (.scalar ⟨.i64, true, raw⟩))
        , .immediate none
        , .immediate (some (.bool c1))
        , .immediate none
        , .dead
        , .dead ]
    have hReach1a : Reach Captured.body_0 sStart sBb2s2 :=
      reach_of_stepN (n := 5) rfl
    have hStep1b : evalStep (bodyProg Captured.body_0) 0 sBb2s2 = .step sBb2s3 :=
      step_scalar_assign_i64 hTrunc ⟨_, rfl, rfl⟩ rfl rfl ⟨_, rfl⟩ rfl
    have hReach1c : Reach Captured.body_0 sBb2s3 sBb2Term :=
      reach_of_stepN (n := 1) rfl
    have hReach1 : Reach Captured.body_0 sStart sBb2Term :=
      reach_trans hReach1a (reach_prepend hStep1b hReach1c)
    cases hc1 : c1 with
    | true =>
      have hLt2 : x < 2 := by
        have h' : x < decodeScalar ⟨.i64, true, truncateBits .i64 (BitVec.ofNat 128 2)⟩ :=
          of_decide_eq_true hc1
        rw [decodeScalar_i64_trunc_lit2] at h'
        exact h'
      have hExec :
          Executes Captured.body_0 sStart
            (.scalar ⟨.i64, true, BitVec.ofNat 128 2⟩) := by
        refine executes_prepend hReach1 ?_
        dsimp only [sBb2Term]
        rw [hc1]
        exact run_executes (fuel := 8) rfl
      refine ⟨⟨.i64, true, BitVec.ofNat 128 2⟩, hExec, ?_⟩
      dsimp only [Spec.clampSubleadCapContract, scalarAsInt]
      rw [decodeScalar_i64_lit2]
      refine ⟨by decide, by decide, (fun h => by cases h), fun _ =>
        ⟨fun _ => rfl,
         fun hRange => False.elim ((Int.not_le_of_gt hLt2) hRange.1),
         fun hGt4 =>
           False.elim ((Int.lt_irrefl (4 : Int))
             (Int.lt_trans (Int.lt_trans hGt4 hLt2) (by decide : (2 : Int) < 4)))⟩⟩
    | false =>
      have hNotLt2 : ¬ (x < 2) := by
        intro hLt
        have h' : x < decodeScalar ⟨.i64, true, truncateBits .i64 (BitVec.ofNat 128 2)⟩ := by
          rw [decodeScalar_i64_trunc_lit2]; exact hLt
        have hT : c1 = true := decide_eq_true h'
        rw [hc1] at hT
        cases hT
      have hGe2 : 2 ≤ x := Int.not_lt.mp hNotLt2
      let c2 : Bool :=
        decide (x > decodeScalar ⟨.i64, true, truncateBits .i64 (BitVec.ofNat 128 4)⟩)
      let sBb4s3 : State :=
        mkState 4 3
          [ .immediate none
          , .immediate (some (.bool true))
          , .immediate (some (.scalar ⟨.i64, true, raw⟩))
          , .immediate none
          , .immediate none
          , .dead
          , .immediate none
          , .immediate none ]
      let sBb4s4 : State :=
        mkState 4 4
          [ .immediate none
          , .immediate (some (.bool true))
          , .immediate (some (.scalar ⟨.i64, true, raw⟩))
          , .immediate none
          , .immediate none
          , .dead
          , .immediate none
          , .immediate (some (.scalar ⟨.i64, true, raw⟩)) ]
      let sBb4Term : State :=
        mkState 4 5
          [ .immediate none
          , .immediate (some (.bool true))
          , .immediate (some (.scalar ⟨.i64, true, raw⟩))
          , .immediate none
          , .immediate none
          , .dead
          , .immediate (some (.bool c2))
          , .immediate none ]
      have hReach2a : Reach Captured.body_0 sBb2Term sBb4s3 := by
        dsimp only [sBb2Term]
        rw [hc1]
        exact reach_of_stepN (n := 4) rfl
      have hStep2b : evalStep (bodyProg Captured.body_0) 0 sBb4s3 = .step sBb4s4 :=
        step_scalar_assign_i64 hTrunc ⟨_, rfl, rfl⟩ rfl rfl ⟨_, rfl⟩ rfl
      have hReach2c : Reach Captured.body_0 sBb4s4 sBb4Term :=
        reach_of_stepN (n := 1) rfl
      have hReach2 : Reach Captured.body_0 sBb2Term sBb4Term :=
        reach_trans hReach2a (reach_prepend hStep2b hReach2c)
      cases hc2 : c2 with
      | true =>
        have hGt4 : 4 < x := by
          have h' : x > decodeScalar ⟨.i64, true, truncateBits .i64 (BitVec.ofNat 128 4)⟩ :=
            of_decide_eq_true hc2
          rw [decodeScalar_i64_trunc_lit4] at h'
          exact h'
        have hExec :
            Executes Captured.body_0 sStart
              (.scalar ⟨.i64, true, BitVec.ofNat 128 4⟩) := by
          refine executes_prepend hReach1 (executes_prepend hReach2 ?_)
          dsimp only [sBb4Term]
          rw [hc2]
          exact run_executes (fuel := 10) rfl
        refine ⟨⟨.i64, true, BitVec.ofNat 128 4⟩, hExec, ?_⟩
        dsimp only [Spec.clampSubleadCapContract, scalarAsInt]
        rw [decodeScalar_i64_lit4]
        refine ⟨by decide, by decide, (fun h => by cases h), fun _ =>
          ⟨fun hLt => False.elim (hNotLt2 hLt),
           fun hRange => False.elim ((Int.not_le_of_gt hGt4) hRange.2),
           fun _ => rfl⟩⟩
      | false =>
        have hNotGt4 : ¬ (4 < x) := by
          intro hGt
          have h' : x > decodeScalar ⟨.i64, true, truncateBits .i64 (BitVec.ofNat 128 4)⟩ := by
            rw [decodeScalar_i64_trunc_lit4]; exact hGt
          have hT : c2 = true := decide_eq_true h'
          rw [hc2] at hT
          cases hT
        have hLe4 : x ≤ 4 := Int.not_lt.mp hNotGt4
        let sBb6s1 : State :=
          mkState 6 1
            [ .immediate none
            , .immediate (some (.bool true))
            , .immediate (some (.scalar ⟨.i64, true, raw⟩))
            , .immediate none
            , .immediate none
            , .dead
            , .immediate none
            , .dead ]
        let sBb6s2 : State :=
          mkState 6 2
            [ .immediate (some (.scalar ⟨.i64, true, raw⟩))
            , .immediate (some (.bool true))
            , .immediate (some (.scalar ⟨.i64, true, raw⟩))
            , .immediate none
            , .immediate none
            , .dead
            , .immediate none
            , .dead ]
        have hReach3a : Reach Captured.body_0 sBb4Term sBb6s1 := by
          dsimp only [sBb4Term]
          rw [hc2]
          exact reach_of_stepN (n := 2) rfl
        have hStep3b : evalStep (bodyProg Captured.body_0) 0 sBb6s1 = .step sBb6s2 :=
          step_scalar_assign_i64 hTrunc ⟨_, rfl, rfl⟩ rfl rfl ⟨_, rfl⟩ rfl
        have hExec :
            Executes Captured.body_0 sStart (.scalar ⟨.i64, true, raw⟩) :=
          executes_prepend hReach1
            (executes_prepend hReach2
              (executes_prepend hReach3a
                (.next hStep3b (run_executes (fuel := 7) rfl))))
        refine ⟨⟨.i64, true, raw⟩, hExec, ?_⟩
        dsimp only [Spec.clampSubleadCapContract, scalarAsInt]
        exact ⟨hGe2, hLe4, (fun h => by cases h), fun _ =>
          ⟨fun hLt => False.elim (hNotLt2 hLt),
           fun _ => rfl,
           fun hGt => False.elim (hNotGt4 hGt)⟩⟩

private theorem clamp_contract_satisfied :
    BodyContractSatisfied Captured.program 0 Captured.body_0
      Spec.clampSubleadCapContract := by
  refine ⟨rfl, rfl, fun args hValid => ?_⟩
  let ⟨hasOverride, raw, hArgs, hTrunc⟩ := clamp_valid_args_inv hValid
  subst hArgs
  let ⟨ret, hExec, hPost⟩ := clamp_executes_spec hasOverride raw hTrunc
  have ⟨hWf, hNDiv, hBeh⟩ :=
    totalNormal_of_executes (p := Captured.program) (defId := 0) rfl rfl hValid hExec rfl
  refine ⟨fun _ => hWf, fun _ => ⟨fun out hOut => ?_, fun _ => hNDiv⟩⟩
  rw [hBeh out hOut]
  exact hPost

private theorem clamp_body_verified :
    BodyVerified Captured.program 0 Captured.body_0
      (Spec.specs.safety Captured.body_0.identity) := by
  refine ⟨rfl, rfl, fun args hValid _ => ?_⟩
  exact (clamp_contract_satisfied.2.2 args hValid).1 (fun h => by cases h)

private theorem clamp_pre_inhabited :
    ContractPreInhabited Captured.body_0 Spec.clampSubleadCapContract := by
  refine ⟨[.bool false, .scalar ⟨.i64, true, BitVec.ofNat 128 0⟩], ?_,
    ⟨(fun h => by cases h), trivial⟩⟩
  have hZeroLt : (BitVec.ofNat 128 0).toNat < intWidthModulus .i64 := by
    rw [bv128_ofNat_toNat_small (by decide)]; decide
  dsimp only [ValidEntryArgs]
  exact checkArgsMatch_cons_iff.mpr
    ⟨.bool false, [.scalar ⟨.i64, true, BitVec.ofNat 128 0⟩], rfl,
     checkVal_bool_iff.mpr ⟨false, rfl⟩,
     checkArgsMatch_cons_iff.mpr
       ⟨.scalar ⟨.i64, true, BitVec.ofNat 128 0⟩, [], rfl,
        checkVal_scalar_of_toNat_lt hZeroLt, rfl⟩⟩

/-! ## Proof 2: `dgate_invariants::should_reset_warm_session` (`Captured.body_1`) -/

private theorem reset_valid_args_inv {args : List Val}
    (hValid : ValidEntryArgs Captured.body_1 args) :
    ∃ (errs : BitVec 128) (compacted : Bool)
      (tasks turns maxTasks maxTurns : BitVec 128),
      args =
        [ .scalar ⟨.i64, false, errs⟩
        , .bool compacted
        , .scalar ⟨.i64, false, tasks⟩
        , .scalar ⟨.i64, false, turns⟩
        , .scalar ⟨.i64, false, maxTasks⟩
        , .scalar ⟨.i64, false, maxTurns⟩ ] ∧
      truncateBits .i64 errs = errs ∧
      truncateBits .i64 tasks = tasks ∧
      truncateBits .i64 turns = turns ∧
      truncateBits .i64 maxTasks = maxTasks ∧
      truncateBits .i64 maxTurns = maxTurns := by
  dsimp only [ValidEntryArgs] at hValid
  have ⟨v1, r1, h1, c1, hr1⟩ := checkArgsMatch_cons_iff.mp hValid
  have ⟨errs, he1, ht1⟩ := checkVal_int_iff.mp c1
  have ⟨v2, r2, h2, c2, hr2⟩ := checkArgsMatch_cons_iff.mp hr1
  have ⟨comp, he2⟩ := checkVal_bool_iff.mp c2
  have ⟨v3, r3, h3, c3, hr3⟩ := checkArgsMatch_cons_iff.mp hr2
  have ⟨tasks, he3, ht3⟩ := checkVal_int_iff.mp c3
  have ⟨v4, r4, h4, c4, hr4⟩ := checkArgsMatch_cons_iff.mp hr3
  have ⟨turns, he4, ht4⟩ := checkVal_int_iff.mp c4
  have ⟨v5, r5, h5, c5, hr5⟩ := checkArgsMatch_cons_iff.mp hr4
  have ⟨maxTasks, he5, ht5⟩ := checkVal_int_iff.mp c5
  have ⟨v6, r6, h6, c6, hr6⟩ := checkArgsMatch_cons_iff.mp hr5
  have ⟨maxTurns, he6, ht6⟩ := checkVal_int_iff.mp c6
  have hNil := checkArgsMatch_nil_iff.mp hr6
  subst h1; subst he1; subst h2; subst he2; subst h3; subst he3
  subst h4; subst he4; subst h5; subst he5; subst h6; subst he6; subst hNil
  exact ⟨errs, comp, tasks, turns, maxTasks, maxTurns, rfl,
    ht1, ht3, ht4, ht5, ht6⟩

private theorem reset_executes_spec
    (errs : BitVec 128) (compacted : Bool)
    (tasks turns maxTasks maxTurns : BitVec 128)
    (hErrs : truncateBits .i64 errs = errs)
    (hTasks : truncateBits .i64 tasks = tasks)
    (hTurns : truncateBits .i64 turns = turns)
    (hMaxTasks : truncateBits .i64 maxTasks = maxTasks)
    (hMaxTurns : truncateBits .i64 maxTurns = maxTurns) :
    let args : List Val :=
      [ .scalar ⟨.i64, false, errs⟩
      , .bool compacted
      , .scalar ⟨.i64, false, tasks⟩
      , .scalar ⟨.i64, false, turns⟩
      , .scalar ⟨.i64, false, maxTasks⟩
      , .scalar ⟨.i64, false, maxTurns⟩ ]
    ∃ ret : Bool,
      Executes Captured.body_1
        (mkState 0 0 (initLocalsLoop Captured.body_1 args 0 Captured.body_1.locals))
        (.bool ret) ∧
      Spec.shouldResetWarmSessionContract.postReturn { args := args }
        ⟨.bool ret, ⟨[]⟩⟩ := by
  let eInt : Int := decodeScalar ⟨.i64, false, errs⟩
  let tInt : Int := decodeScalar ⟨.i64, false, tasks⟩
  let uInt : Int := decodeScalar ⟨.i64, false, turns⟩
  let mtInt : Int := decodeScalar ⟨.i64, false, maxTasks⟩
  let muInt : Int := decodeScalar ⟨.i64, false, maxTurns⟩
  let c1 : Bool :=
    decide (eInt ≥ decodeScalar ⟨.i64, false, truncateBits .i64 (BitVec.ofNat 128 2)⟩)
  let baseSlots : List LocalSlot :=
    [ .immediate none
    , .immediate (some (.scalar ⟨.i64, false, errs⟩))
    , .immediate (some (.bool compacted))
    , .immediate (some (.scalar ⟨.i64, false, tasks⟩))
    , .immediate (some (.scalar ⟨.i64, false, turns⟩))
    , .immediate (some (.scalar ⟨.i64, false, maxTasks⟩))
    , .immediate (some (.scalar ⟨.i64, false, maxTurns⟩)) ]
  let sStart : State :=
    mkState 0 0
      (initLocalsLoop Captured.body_1
        [ .scalar ⟨.i64, false, errs⟩
        , .bool compacted
        , .scalar ⟨.i64, false, tasks⟩
        , .scalar ⟨.i64, false, turns⟩
        , .scalar ⟨.i64, false, maxTasks⟩
        , .scalar ⟨.i64, false, maxTurns⟩ ]
        0 Captured.body_1.locals)
  let sBb0s2 : State :=
    mkState 0 2
      (baseSlots ++
        [ .immediate none, .immediate none
        , .dead, .dead, .dead, .dead, .dead, .dead ])
  let sBb0s3 : State :=
    mkState 0 3
      (baseSlots ++
        [ .immediate none, .immediate (some (.scalar ⟨.i64, false, errs⟩))
        , .dead, .dead, .dead, .dead, .dead, .dead ])
  let sBb0Term : State :=
    mkState 0 4
      (baseSlots ++
        [ .immediate (some (.bool c1))
        , .immediate none
        , .dead, .dead, .dead, .dead, .dead, .dead ])
  have hReach0a : Reach Captured.body_1 sStart sBb0s2 :=
    reach_of_stepN (n := 2) rfl
  have hStep0b : evalStep (bodyProg Captured.body_1) 0 sBb0s2 = .step sBb0s3 :=
    step_scalar_assign_i64 hErrs ⟨_, rfl, rfl⟩ rfl rfl ⟨_, rfl⟩ rfl
  have hReach0c : Reach Captured.body_1 sBb0s3 sBb0Term :=
    reach_of_stepN (n := 1) rfl
  have hReach0 : Reach Captured.body_1 sStart sBb0Term :=
    reach_trans hReach0a (reach_prepend hStep0b hReach0c)
  cases hc1 : c1 with
  | true =>
    have hGe2 : 2 ≤ eInt := by
      have h' : eInt ≥ decodeScalar ⟨.i64, false, truncateBits .i64 (BitVec.ofNat 128 2)⟩ :=
        of_decide_eq_true hc1
      rw [decodeScalar_u64_trunc_lit2] at h'
      exact h'
    have hExec : Executes Captured.body_1 sStart (.bool true) := by
      refine executes_prepend hReach0 ?_
      dsimp only [sBb0Term, baseSlots]
      rw [hc1]
      exact run_executes (fuel := 9) rfl
    refine ⟨true, hExec, ?_⟩
    dsimp only [Spec.shouldResetWarmSessionContract, scalarAsInt]
    exact ⟨fun _ => Or.inl hGe2, fun _ => rfl⟩
  | false =>
    have hNotGe2 : ¬ (2 ≤ eInt) := by
      intro hGe
      have h' : eInt ≥ decodeScalar ⟨.i64, false, truncateBits .i64 (BitVec.ofNat 128 2)⟩ := by
        rw [decodeScalar_u64_trunc_lit2]; exact hGe
      have hT : c1 = true := decide_eq_true h'
      rw [hc1] at hT
      cases hT
    let sBb2Term : State :=
      mkState 2 3
        (baseSlots ++
          [ .immediate none
          , .dead
          , .immediate (some (.bool compacted))
          , .dead, .dead, .dead, .dead, .dead ])
    have hReach2 : Reach Captured.body_1 sBb0Term sBb2Term := by
      dsimp only [sBb0Term, baseSlots]
      rw [hc1]
      exact reach_of_stepN (n := 4) rfl
    cases compacted with
    | true =>
      have hExec : Executes Captured.body_1 sStart (.bool true) := by
        refine executes_prepend hReach0 (executes_prepend hReach2 ?_)
        dsimp only [sBb2Term, baseSlots]
        exact run_executes (fuel := 7) rfl
      refine ⟨true, hExec, ?_⟩
      dsimp only [Spec.shouldResetWarmSessionContract, scalarAsInt]
      exact ⟨fun _ => Or.inr (Or.inl rfl), fun _ => rfl⟩
    | false =>
      let c3 : Bool := decide (tInt ≥ mtInt)
      let sBb3s2 : State :=
        mkState 3 2
          (baseSlots ++
            [ .immediate none, .dead, .immediate none
            , .immediate none, .immediate none
            , .dead, .dead, .dead ])
      let sBb3s3 : State :=
        mkState 3 3
          (baseSlots ++
            [ .immediate none, .dead, .immediate none
            , .immediate none, .immediate (some (.scalar ⟨.i64, false, tasks⟩))
            , .dead, .dead, .dead ])
      let sBb3s4 : State :=
        mkState 3 4
          (baseSlots ++
            [ .immediate none, .dead, .immediate none
            , .immediate none, .immediate (some (.scalar ⟨.i64, false, tasks⟩))
            , .immediate none, .dead, .dead ])
      let sBb3s5 : State :=
        mkState 3 5
          (baseSlots ++
            [ .immediate none, .dead, .immediate none
            , .immediate none, .immediate (some (.scalar ⟨.i64, false, tasks⟩))
            , .immediate (some (.scalar ⟨.i64, false, maxTasks⟩)), .dead, .dead ])
      let sBb3Term : State :=
        mkState 3 6
          (baseSlots ++
            [ .immediate none, .dead, .immediate none
            , .immediate (some (.bool c3))
            , .immediate none, .immediate none, .dead, .dead ])
      have hReach3a : Reach Captured.body_1 sBb2Term sBb3s2 := by
        dsimp only [sBb2Term, baseSlots]
        exact reach_of_stepN (n := 3) rfl
      have hStep3b : evalStep (bodyProg Captured.body_1) 0 sBb3s2 = .step sBb3s3 :=
        step_scalar_assign_i64 hTasks ⟨_, rfl, rfl⟩ rfl rfl ⟨_, rfl⟩ rfl
      have hReach3c : Reach Captured.body_1 sBb3s3 sBb3s4 :=
        reach_of_stepN (n := 1) rfl
      have hStep3d : evalStep (bodyProg Captured.body_1) 0 sBb3s4 = .step sBb3s5 :=
        step_scalar_assign_i64 hMaxTasks ⟨_, rfl, rfl⟩ rfl rfl ⟨_, rfl⟩ rfl
      have hReach3e : Reach Captured.body_1 sBb3s5 sBb3Term :=
        reach_of_stepN (n := 1) rfl
      have hReach3 : Reach Captured.body_1 sBb2Term sBb3Term :=
        reach_trans hReach3a
          (reach_prepend hStep3b
            (reach_trans hReach3c (reach_prepend hStep3d hReach3e)))
      cases hc3 : c3 with
      | true =>
        have hGeTasks : mtInt ≤ tInt := of_decide_eq_true hc3
        have hExec : Executes Captured.body_1 sStart (.bool true) := by
          refine executes_prepend hReach0
            (executes_prepend hReach2 (executes_prepend hReach3 ?_))
          dsimp only [sBb3Term, baseSlots]
          rw [hc3]
          exact run_executes (fuel := 10) rfl
        refine ⟨true, hExec, ?_⟩
        dsimp only [Spec.shouldResetWarmSessionContract, scalarAsInt]
        exact ⟨fun _ => Or.inr (Or.inr (Or.inl hGeTasks)), fun _ => rfl⟩
      | false =>
        have hNotGeTasks : ¬ (mtInt ≤ tInt) := by
          intro hGe
          have hT : c3 = true := decide_eq_true hGe
          rw [hc3] at hT
          cases hT
        let c4 : Bool := decide (uInt ≥ muInt)
        let sBb6s3 : State :=
          mkState 6 3
            (baseSlots ++
              [ .immediate none, .dead, .immediate none
              , .immediate none, .dead, .dead
              , .immediate none, .dead ])
        let sBb6s4 : State :=
          mkState 6 4
            (baseSlots ++
              [ .immediate none, .dead, .immediate none
              , .immediate none, .dead, .dead
              , .immediate (some (.scalar ⟨.i64, false, turns⟩)), .dead ])
        let sBb6s5 : State :=
          mkState 6 5
            (baseSlots ++
              [ .immediate none, .dead, .immediate none
              , .immediate none, .dead, .dead
              , .immediate (some (.scalar ⟨.i64, false, turns⟩))
              , .immediate none ])
        let sBb6s6 : State :=
          mkState 6 6
            (baseSlots ++
              [ .immediate none, .dead, .immediate none
              , .immediate none, .dead, .dead
              , .immediate (some (.scalar ⟨.i64, false, turns⟩))
              , .immediate (some (.scalar ⟨.i64, false, maxTurns⟩)) ])
        have hReach4a : Reach Captured.body_1 sBb3Term sBb6s3 := by
          dsimp only [sBb3Term, baseSlots]
          rw [hc3]
          exact reach_of_stepN (n := 4) rfl
        have hStep4b : evalStep (bodyProg Captured.body_1) 0 sBb6s3 = .step sBb6s4 :=
          step_scalar_assign_i64 hTurns ⟨_, rfl, rfl⟩ rfl rfl ⟨_, rfl⟩ rfl
        have hReach4c : Reach Captured.body_1 sBb6s4 sBb6s5 :=
          reach_of_stepN (n := 1) rfl
        have hStep4d : evalStep (bodyProg Captured.body_1) 0 sBb6s5 = .step sBb6s6 :=
          step_scalar_assign_i64 hMaxTurns ⟨_, rfl, rfl⟩ rfl rfl ⟨_, rfl⟩ rfl
        have hExec : Executes Captured.body_1 sStart (.bool c4) :=
          executes_prepend hReach0
            (executes_prepend hReach2
              (executes_prepend hReach3
                (executes_prepend hReach4a
                  (.next hStep4b
                    (executes_prepend hReach4c
                      (.next hStep4d (run_executes (fuel := 8) rfl)))))))
        refine ⟨c4, hExec, ?_⟩
        dsimp only [Spec.shouldResetWarmSessionContract, scalarAsInt]
        constructor
        · intro hTrue
          exact Or.inr (Or.inr (Or.inr (of_decide_eq_true hTrue)))
        · intro hDisj
          cases hDisj with
          | inl hE => exact False.elim (hNotGe2 hE)
          | inr hRest =>
            cases hRest with
            | inl hC => cases hC
            | inr hRest2 =>
              cases hRest2 with
              | inl hT => exact False.elim (hNotGeTasks hT)
              | inr hU => exact decide_eq_true hU

private theorem reset_contract_satisfied :
    BodyContractSatisfied Captured.program 1 Captured.body_1
      Spec.shouldResetWarmSessionContract := by
  refine ⟨rfl, rfl, fun args hValid => ?_⟩
  let ⟨errs, compacted, tasks, turns, maxTasks, maxTurns, hArgs,
       hErrs, hTasks, hTurns, hMaxTasks, hMaxTurns⟩ :=
    reset_valid_args_inv hValid
  subst hArgs
  let ⟨ret, hExec, hPost⟩ :=
    reset_executes_spec errs compacted tasks turns maxTasks maxTurns
      hErrs hTasks hTurns hMaxTasks hMaxTurns
  have ⟨hWf, hNDiv, hBeh⟩ :=
    totalNormal_of_executes (p := Captured.program) (defId := 1) rfl rfl hValid hExec rfl
  refine ⟨fun _ => hWf, fun _ => ⟨fun out hOut => ?_, fun _ => hNDiv⟩⟩
  rw [hBeh out hOut]
  exact hPost

private theorem reset_body_verified :
    BodyVerified Captured.program 1 Captured.body_1
      (Spec.specs.safety Captured.body_1.identity) := by
  refine ⟨rfl, rfl, fun args hValid _ => ?_⟩
  exact (reset_contract_satisfied.2.2 args hValid).1 (fun h => by cases h)

private theorem reset_pre_inhabited :
    ContractPreInhabited Captured.body_1 Spec.shouldResetWarmSessionContract := by
  let z : Val := .scalar ⟨.i64, false, BitVec.ofNat 128 0⟩
  have hZeroLt : (BitVec.ofNat 128 0).toNat < intWidthModulus .i64 := by
    rw [bv128_ofNat_toNat_small (by decide)]; decide
  have hZ : checkVal z (.int .i64 false) = true :=
    checkVal_scalar_of_toNat_lt hZeroLt
  refine ⟨[z, .bool false, z, z, z, z], ?_, ⟨(fun h => by cases h), trivial⟩⟩
  dsimp only [ValidEntryArgs]
  exact checkArgsMatch_cons_iff.mpr
    ⟨z, _, rfl, hZ,
     checkArgsMatch_cons_iff.mpr
       ⟨.bool false, _, rfl, checkVal_bool_iff.mpr ⟨false, rfl⟩,
        checkArgsMatch_cons_iff.mpr
          ⟨z, _, rfl, hZ,
           checkArgsMatch_cons_iff.mpr
             ⟨z, _, rfl, hZ,
              checkArgsMatch_cons_iff.mpr
                ⟨z, _, rfl, hZ,
                 checkArgsMatch_cons_iff.mpr ⟨z, [], rfl, hZ, rfl⟩⟩⟩⟩⟩⟩

/-! ## Top-Level CrateTheorem Verification -/

public theorem verify : Expected.claim := by
  refine ⟨rfl, rfl, rfl, rfl, rfl, rfl, ?_, ?_⟩
  · intro defId body found
    cases defId with
    | zero =>
      have same : Captured.body_0 = body := Option.some.inj found
      subst same
      exact clamp_body_verified
    | succ defId =>
      cases defId with
      | zero =>
        have same : Captured.body_1 = body := Option.some.inj found
        subst same
        exact reset_body_verified
      | succ _ => cases found
  · refine ⟨rfl, ?_, ?_, trivial⟩
    · exact ⟨0, Captured.body_0, rfl, rfl, rfl,
        clamp_contract_satisfied, fun _ => clamp_pre_inhabited⟩
    · exact ⟨1, Captured.body_1, rfl, rfl, rfl,
        reset_contract_satisfied, fun _ => reset_pre_inhabited⟩

end Proof
