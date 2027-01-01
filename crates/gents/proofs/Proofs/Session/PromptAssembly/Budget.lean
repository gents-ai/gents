import Proofs.Session.PromptAssembly.State

/-! The configured threshold arrives as an exact integer budget; production
owns the floating-point percentage conversion in
`provider_input::budget::threshold_budget`. -/

namespace PromptAssembly.Budget

/-- Natural subtraction deliberately matches Rust's `saturating_sub`; `min`
keeps the result beneath the operator's configured output ceiling. -/
def effectiveOutputBudget
    (inputTokens contextWindow configuredMaxOutputTokens : Nat) : Nat :=
  min configuredMaxOutputTokens (contextWindow - inputTokens)

/-- Strict positivity is required: when `inputTokens ≥ contextWindow`,
natural subtraction saturates to zero and the old non-strict safety predicate
admitted a wire request with `max_tokens = 0` (#719). -/
def CanDispatch
    (inputTokens contextWindow configuredMaxOutputTokens : Nat) : Prop :=
  0 < effectiveOutputBudget inputTokens contextWindow configuredMaxOutputTokens

instance (inputTokens contextWindow configuredMaxOutputTokens : Nat) :
    Decidable (CanDispatch inputTokens contextWindow configuredMaxOutputTokens) := by
  unfold CanDispatch
  infer_instance

def configuredThresholdBudget (contextWindow basisPoints : Nat) : Nat :=
  contextWindow * basisPoints / 10000

def effectiveInputBudget
    (configuredThresholdBudget contextWindow : Nat) : Nat :=
  min configuredThresholdBudget contextWindow

/-- The output a compacting request reserves inside the window: the
configured max output, but never more than a quarter of the window, so an
unbounded or implausible ceiling cannot starve the input. -/
def compactionOutputReserve (contextWindow maxOutputTokens : Nat) : Nat :=
  min maxOutputTokens (contextWindow / 4)

/-- The input budget compaction keeps a request within, in provider tokens:
the configured threshold of the window, and never more than the window less
the output the request reserves. After a provider overflow the window is the
provider's stated limit. -/
def compactionInputBudget (contextWindow basisPoints maxOutputTokens : Nat) : Nat :=
  min (effectiveInputBudget (configuredThresholdBudget contextWindow basisPoints) contextWindow)
    (contextWindow - compactionOutputReserve contextWindow maxOutputTokens)

theorem compaction_input_budget_le_effective (contextWindow basisPoints maxOutputTokens : Nat) :
    compactionInputBudget contextWindow basisPoints maxOutputTokens ≤
      effectiveInputBudget (configuredThresholdBudget contextWindow basisPoints)
        contextWindow :=
  Nat.min_le_left _ _

/-- A request within the compaction budget leaves its reserved output inside
the window. -/
theorem compaction_input_budget_reserves_output (contextWindow basisPoints maxOutputTokens : Nat) :
    compactionInputBudget contextWindow basisPoints maxOutputTokens +
        compactionOutputReserve contextWindow maxOutputTokens ≤ contextWindow := by
  unfold compactionInputBudget compactionOutputReserve
  have hreserve : min maxOutputTokens (contextWindow / 4) ≤ contextWindow :=
    (Nat.min_le_right _ _).trans (Nat.div_le_self _ _)
  have hmin := Nat.min_le_right
    (effectiveInputBudget (configuredThresholdBudget contextWindow basisPoints) contextWindow)
    (contextWindow - min maxOutputTokens (contextWindow / 4))
  omega

/-- The recovery band: four fifths of the effective input budget. The whole
request right after a reduction fits it, so the next turns grow back toward
the threshold instead of crossing it again straight away. -/
def recoveryBandBudget (effectiveInputBudget : Nat) : Nat :=
  4 * effectiveInputBudget / 5

/-- The retained tail after a reduction: the configured keep-recent cap,
else what the recovery band leaves after the fixed provider-input layers and
the rolling checkpoint's reserve (the summary call's output cap). Natural
subtraction matches Rust's saturating subtraction. -/
def compactionRetentionTarget
    (configuredKeepRecent effectiveInputBudget fixedInput summaryReserve : Nat) : Nat :=
  min configuredKeepRecent (recoveryBandBudget effectiveInputBudget - fixedInput - summaryReserve)

def summaryOutputCeiling
    (configuredMaxOutputTokens contextWindow : Nat) : Nat :=
  min configuredMaxOutputTokens (max 1 ((contextWindow + 3) / 4))

def rollingSummaryInputBudget
    (contextWindow effectiveMaxOutputTokens : Nat) : Nat :=
  if effectiveMaxOutputTokens < contextWindow
  then contextWindow - effectiveMaxOutputTokens
  else contextWindow

theorem compaction_retention_le_configured
    (configuredKeepRecent effectiveInputBudget fixedInput summaryReserve : Nat) :
    compactionRetentionTarget configuredKeepRecent effectiveInputBudget fixedInput
        summaryReserve ≤ configuredKeepRecent := by
  exact Nat.min_le_left _ _

theorem compaction_retention_le_available
    (configuredKeepRecent effectiveInputBudget fixedInput summaryReserve : Nat) :
    compactionRetentionTarget configuredKeepRecent effectiveInputBudget fixedInput
        summaryReserve ≤ effectiveInputBudget - fixedInput := by
  unfold compactionRetentionTarget recoveryBandBudget
  have htarget : min configuredKeepRecent
      (4 * effectiveInputBudget / 5 - fixedInput - summaryReserve) ≤
      4 * effectiveInputBudget / 5 - fixedInput - summaryReserve := Nat.min_le_right _ _
  omega

/-- The recovery band invariant on the retention target: when the fixed
layers and the checkpoint's reserve fit the band, fixed layers plus reserve
plus the target are at most four fifths of the budget. The reduced request
attains it only when the retained latest turn fits the target and the
checkpoint stays within its reserve; the engine keeps the latest turn whole,
so a larger turn lands above the band. -/
theorem compaction_post_request_within_recovery_band
    (configuredKeepRecent effectiveInputBudget fixedInput summaryReserve : Nat)
    (hfits : fixedInput + summaryReserve ≤ recoveryBandBudget effectiveInputBudget) :
    fixedInput + summaryReserve +
        compactionRetentionTarget configuredKeepRecent effectiveInputBudget fixedInput
          summaryReserve ≤
      recoveryBandBudget effectiveInputBudget := by
  unfold compactionRetentionTarget
  have htarget : min configuredKeepRecent
      (recoveryBandBudget effectiveInputBudget - fixedInput - summaryReserve) ≤
      recoveryBandBudget effectiveInputBudget - fixedInput - summaryReserve :=
    Nat.min_le_right _ _
  omega

/-- The whole reserve the checkpoint costs the request it replaces: the rolling
summary's output cap plus the tokens of the user messages kept verbatim. -/
def checkpointReserve (summaryReserve keptReserve : Nat) : Nat :=
  summaryReserve + keptReserve

/-- Without kept user messages the checkpoint reserves only the summary's
output cap. -/
theorem checkpoint_reserve_zero_kept (summaryReserve : Nat) :
    checkpointReserve summaryReserve 0 = summaryReserve := by
  simp [checkpointReserve]

/-- The recovery band invariant with both parts of the checkpoint reserve
reserved: fixed layers plus the reserve plus the target stay within the band,
so the kept messages cannot push the next turn over it. -/
theorem compaction_post_request_within_recovery_band_checkpoint
    (configuredKeepRecent effectiveInputBudget fixedInput summaryReserve keptReserve : Nat)
    (hfits : fixedInput + checkpointReserve summaryReserve keptReserve ≤
      recoveryBandBudget effectiveInputBudget) :
    fixedInput + checkpointReserve summaryReserve keptReserve +
        compactionRetentionTarget configuredKeepRecent effectiveInputBudget fixedInput
          (checkpointReserve summaryReserve keptReserve) ≤
      recoveryBandBudget effectiveInputBudget :=
  compaction_post_request_within_recovery_band configuredKeepRecent effectiveInputBudget
    fixedInput (checkpointReserve summaryReserve keptReserve) hfits

/-- Kept user messages never take more than a quarter of the input budget, so
a small model is not filled by them, and never more than their own ceiling. -/
def keptMessagesCap (effectiveInputBudget : Nat) : Nat :=
  min 20000 (effectiveInputBudget / 4)

/-- The kept-message ceiling is fixed, whatever the model's budget. -/
theorem kept_messages_cap_le_ceiling (effectiveInputBudget : Nat) :
    keptMessagesCap effectiveInputBudget ≤ 20000 :=
  Nat.min_le_left _ _

/-- Kept user messages leave at least three quarters of the input budget for
the request they are carried in. -/
theorem four_kept_messages_cap_le_budget (effectiveInputBudget : Nat) :
    4 * keptMessagesCap effectiveInputBudget ≤ effectiveInputBudget := by
  unfold keptMessagesCap
  have hquarter : min 20000 (effectiveInputBudget / 4) ≤ effectiveInputBudget / 4 :=
    Nat.min_le_right _ _
  have hdiv : 4 * (effectiveInputBudget / 4) ≤ effectiveInputBudget := by omega
  omega

/-- Kept messages only take what the rest of the checkpoint leaves free, so they never turn a request that fits into one that does not. -/
def keptMessagesRoom (effectiveInputBudget fixedInput summaryReserve retainedTokens : Nat) : Nat :=
  min (keptMessagesCap effectiveInputBudget)
    (recoveryBandBudget effectiveInputBudget - fixedInput - summaryReserve - retainedTokens)

/-- The room left for kept messages never exceeds their own cap. -/
theorem kept_messages_room_le_cap (b fixed summary retained : Nat) :
    keptMessagesRoom b fixed summary retained ≤ keptMessagesCap b := by
  unfold keptMessagesRoom
  generalize keptMessagesCap b = cap
  generalize recoveryBandBudget b = band
  omega

/-- Once the fixed layers and reserve fill the recovery band, no kept messages fit. -/
theorem kept_messages_room_zero_without_space (b fixed summary retained : Nat)
    (h : recoveryBandBudget b ≤ fixed + summary + retained) :
    keptMessagesRoom b fixed summary retained = 0 := by
  unfold keptMessagesRoom
  generalize keptMessagesCap b = cap at h ⊢
  generalize recoveryBandBudget b = band at h ⊢
  omega

/-- Any positive kept-message room still fits inside the recovery band. -/
theorem kept_messages_room_within_band (b fixed summary retained : Nat)
    (h : 0 < keptMessagesRoom b fixed summary retained) :
    fixed + summary + retained + keptMessagesRoom b fixed summary retained ≤
      recoveryBandBudget b := by
  unfold keptMessagesRoom at h ⊢
  generalize keptMessagesCap b = cap at h ⊢
  generalize recoveryBandBudget b = band at h ⊢
  omega

/-- Taking a larger retained reserve never leaves more room for kept messages, so the reserve taken before the split (retained = 0) is an upper bound. -/
theorem kept_messages_room_antitone_retained (b f s r r' : Nat) (h : r ≤ r') :
    keptMessagesRoom b f s r' ≤ keptMessagesRoom b f s r := by
  unfold keptMessagesRoom
  generalize keptMessagesCap b = cap
  generalize recoveryBandBudget b = band
  omega

/-- When nothing binds but the band, the retained tail is exactly what the
band leaves: the band is filled, not under-used. -/
theorem compaction_retention_fills_recovery_band
    (effectiveInputBudget fixedInput summaryReserve : Nat)
    (hfits : fixedInput + summaryReserve ≤ recoveryBandBudget effectiveInputBudget) :
    fixedInput + summaryReserve +
        compactionRetentionTarget (recoveryBandBudget effectiveInputBudget)
          effectiveInputBudget fixedInput summaryReserve =
      recoveryBandBudget effectiveInputBudget := by
  unfold compactionRetentionTarget
  have hle : recoveryBandBudget effectiveInputBudget - fixedInput - summaryReserve ≤
      recoveryBandBudget effectiveInputBudget := by omega
  rw [Nat.min_eq_right hle]
  omega

theorem rolling_summary_preserves_configured_output
    {inputTokens contextWindow effectiveMaxOutputTokens : Nat}
    (hceiling : effectiveMaxOutputTokens < contextWindow)
    (hinput : inputTokens ≤
      rollingSummaryInputBudget contextWindow effectiveMaxOutputTokens) :
    effectiveOutputBudget inputTokens contextWindow effectiveMaxOutputTokens =
      effectiveMaxOutputTokens := by
  unfold rollingSummaryInputBudget at hinput
  rw [if_pos hceiling] at hinput
  unfold effectiveOutputBudget
  apply Nat.min_eq_left
  omega

inductive ThresholdDecision where
  | notNeeded
  | reduceEligible
  deriving DecidableEq, Repr

def decideThreshold (inputTokens effectiveInputBudget : Nat) : ThresholdDecision :=
  if inputTokens ≤ effectiveInputBudget then .notNeeded else .reduceEligible

def ExceedsInputBudget
    (promptTokens requestTokens configuredThresholdBudget contextWindow : Nat) : Prop :=
  decideThreshold (promptTokens + requestTokens)
    (effectiveInputBudget configuredThresholdBudget contextWindow) = .reduceEligible

instance (promptTokens requestTokens configuredThresholdBudget contextWindow : Nat) :
    Decidable (ExceedsInputBudget promptTokens requestTokens configuredThresholdBudget
      contextWindow) := by
  unfold ExceedsInputBudget
  infer_instance

theorem exceeds_input_budget_iff
    (promptTokens requestTokens configuredThresholdBudget contextWindow : Nat) :
    ExceedsInputBudget promptTokens requestTokens configuredThresholdBudget contextWindow ↔
      effectiveInputBudget configuredThresholdBudget contextWindow <
        promptTokens + requestTokens := by
  simp [ExceedsInputBudget, decideThreshold, Nat.not_le]

theorem effective_input_le_configured
    (configuredThresholdBudget contextWindow : Nat) :
    effectiveInputBudget configuredThresholdBudget contextWindow ≤
      configuredThresholdBudget := by
  exact Nat.min_le_left _ _

theorem effective_input_le_context
    (configuredThresholdBudget contextWindow : Nat) :
    effectiveInputBudget configuredThresholdBudget contextWindow ≤ contextWindow := by
  exact Nat.min_le_right _ _

theorem dynamic_output_is_provider_safe
    {inputTokens contextWindow configuredMaxOutputTokens : Nat}
    (hinput : inputTokens ≤ contextWindow) :
    inputTokens + effectiveOutputBudget inputTokens contextWindow
      configuredMaxOutputTokens ≤ contextWindow := by
  calc
    inputTokens + effectiveOutputBudget inputTokens contextWindow
        configuredMaxOutputTokens ≤ inputTokens + (contextWindow - inputTokens) :=
      Nat.add_le_add_left (Nat.min_le_right _ _) inputTokens
    _ = contextWindow := Nat.add_sub_of_le hinput

theorem positive_capacity_can_dispatch
    {inputTokens contextWindow configuredMaxOutputTokens : Nat}
    (hinput : inputTokens < contextWindow)
    (houtput : 0 < configuredMaxOutputTokens) :
    CanDispatch inputTokens contextWindow configuredMaxOutputTokens := by
  simp [CanDispatch, effectiveOutputBudget, houtput,
    Nat.sub_pos_iff_lt.mpr hinput]

theorem can_dispatch_has_positive_capacity
    {inputTokens contextWindow configuredMaxOutputTokens : Nat}
    (hdispatch : CanDispatch inputTokens contextWindow configuredMaxOutputTokens) :
    0 < configuredMaxOutputTokens ∧ inputTokens < contextWindow := by
  constructor
  · exact lt_of_lt_of_le hdispatch (Nat.min_le_left _ _)
  · exact Nat.sub_pos_iff_lt.mp
      (lt_of_lt_of_le hdispatch (Nat.min_le_right _ _))

theorem can_dispatch_is_provider_safe
    {inputTokens contextWindow configuredMaxOutputTokens : Nat}
    (hdispatch : CanDispatch inputTokens contextWindow configuredMaxOutputTokens) :
    inputTokens + effectiveOutputBudget inputTokens contextWindow
      configuredMaxOutputTokens ≤ contextWindow := by
  exact dynamic_output_is_provider_safe
    (Nat.le_of_lt (can_dispatch_has_positive_capacity hdispatch).2)

theorem within_effective_is_provider_safe
    {promptTokens requestTokens configuredThresholdBudget contextWindow
      configuredMaxOutputTokens : Nat}
    (hwithin : promptTokens + requestTokens ≤
      effectiveInputBudget configuredThresholdBudget contextWindow) :
    promptTokens + requestTokens +
      effectiveOutputBudget (promptTokens + requestTokens) contextWindow
        configuredMaxOutputTokens ≤ contextWindow := by
  exact dynamic_output_is_provider_safe
    (hwithin.trans (effective_input_le_context configuredThresholdBudget contextWindow))

theorem not_exceeds_is_provider_safe
    {promptTokens requestTokens configuredThresholdBudget contextWindow
      configuredMaxOutputTokens : Nat}
    (hnot : ¬ ExceedsInputBudget promptTokens requestTokens configuredThresholdBudget
      contextWindow) :
    promptTokens + requestTokens +
      effectiveOutputBudget (promptTokens + requestTokens) contextWindow
        configuredMaxOutputTokens ≤ contextWindow := by
  apply within_effective_is_provider_safe
  rw [exceeds_input_budget_iff] at hnot
  exact Nat.le_of_not_gt hnot

/-- `run_loop_stream` can issue several provider completions for one durable
request, and tool calls grow the provider input between them, so checking the
budget only at durable-request entry is insufficient: the dispatch guard is a
per-turn obligation. -/

abbrev TurnInputs := List Nat

def EveryDispatchedTurnSafe
    (inputs : TurnInputs) (configuredThresholdBudget contextWindow
      configuredMaxOutputTokens : Nat) : Prop :=
  ∀ inputTokens ∈ inputs,
    ¬ ExceedsInputBudget inputTokens 0 configuredThresholdBudget contextWindow →
    CanDispatch inputTokens contextWindow configuredMaxOutputTokens →
    inputTokens + effectiveOutputBudget inputTokens contextWindow
      configuredMaxOutputTokens ≤ contextWindow

theorem every_dispatched_turn_is_provider_safe
    {inputs : TurnInputs} {configuredThresholdBudget contextWindow
      configuredMaxOutputTokens : Nat} :
    EveryDispatchedTurnSafe inputs configuredThresholdBudget contextWindow
      configuredMaxOutputTokens := by
  intro inputTokens _ _ hdispatch
  exact can_dispatch_is_provider_safe hdispatch

end PromptAssembly.Budget
