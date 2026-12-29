/-! Formal contract for startup crash awareness (N7):
1. Prior-run exit classification from the persisted readiness process state
   captured before startup overwrites it.
2. Every startup persists a structured recovery report.
3. Operator warning and status-report attention flag (`emitNotice`) are raised
   if and only if the prior run ended uncleanly, startup recovery repaired stuck
   work, or a recovery pass failed. -/

namespace Recovery.CrashAwareness

/-- Prior persisted readiness process state observed before startup overwrites it. -/
inductive PriorProcessState where
  | uninitialized
  | recovering
  | ready
  | shuttingDown
  | shutdown
  deriving DecidableEq, Repr

/-- Classification of how the previous runtime process exited. -/
inductive PreviousRunExit where
  | firstStart
  | cleanShutdown
  | unclean
  | unknown
  deriving DecidableEq, Repr

/-- Classify the previous run from the prior persisted readiness row:
`none` means no prior row (first start); `some .shutdown` means an ordered
drain finished cleanly; any other persisted state means the prior process
exited without completing shutdown (e.g. `SIGKILL` or truncated drain). -/
def classifyPreviousExit : Option PriorProcessState → PreviousRunExit
  | none => .firstStart
  | some .shutdown => .cleanShutdown
  | some .uninitialized => .unclean
  | some .recovering => .unclean
  | some .ready => .unclean
  | some .shuttingDown => .unclean

/-- Whether the previous run is known to have ended uncleanly. -/
def previousRunUnclean : PreviousRunExit → Bool
  | .unclean => true
  | .firstStart => false
  | .cleanShutdown => false
  | .unknown => false

structure StartupRecoveryOutcome where
  previousExit : PreviousRunExit
  recoveredAny : Bool
  recoveryFailed : Bool
  deriving DecidableEq, Repr

structure StartupRecoveryDecision where
  persistReport : Bool
  emitNotice : Bool
  deriving DecidableEq, Repr

/-- Decision rule for startup recovery reporting and operator warning / status attention. -/
def decideStartupRecovery (o : StartupRecoveryOutcome) : StartupRecoveryDecision :=
  { persistReport := true
    emitNotice := previousRunUnclean o.previousExit || o.recoveredAny || o.recoveryFailed }

theorem shutdown_classified_clean :
    classifyPreviousExit (some .shutdown) = .cleanShutdown := rfl

theorem first_start_not_unclean :
    previousRunUnclean (classifyPreviousExit none) = false := rfl

theorem non_shutdown_classified_unclean
    {s : PriorProcessState} (h : s ≠ .shutdown) :
    previousRunUnclean (classifyPreviousExit (some s)) = true := by
  cases s with
  | shutdown => exact absurd rfl h
  | uninitialized => rfl
  | recovering => rfl
  | ready => rfl
  | shuttingDown => rfl

theorem report_always_persisted (o : StartupRecoveryOutcome) :
    (decideStartupRecovery o).persistReport = true := rfl

theorem clean_noop_emits_no_notice :
    (decideStartupRecovery
      { previousExit := .cleanShutdown
        recoveredAny := false
        recoveryFailed := false }).emitNotice = false := rfl

theorem first_start_noop_emits_no_notice :
    (decideStartupRecovery
      { previousExit := .firstStart
        recoveredAny := false
        recoveryFailed := false }).emitNotice = false := rfl

theorem unclean_exit_always_emits_notice
    (recoveredAny recoveryFailed : Bool) :
    (decideStartupRecovery
      { previousExit := .unclean
        recoveredAny := recoveredAny
        recoveryFailed := recoveryFailed }).emitNotice = true := by
  simp [decideStartupRecovery, previousRunUnclean]

theorem recovered_work_always_emits_notice
    (previousExit : PreviousRunExit) (recoveryFailed : Bool) :
    (decideStartupRecovery
      { previousExit := previousExit
        recoveredAny := true
        recoveryFailed := recoveryFailed }).emitNotice = true := by
  simp [decideStartupRecovery]

theorem recovery_failure_always_emits_notice
    (previousExit : PreviousRunExit) (recoveredAny : Bool) :
    (decideStartupRecovery
      { previousExit := previousExit
        recoveredAny := recoveredAny
        recoveryFailed := true }).emitNotice = true := by
  simp [decideStartupRecovery]

theorem emit_notice_iff (o : StartupRecoveryOutcome) :
    (decideStartupRecovery o).emitNotice = true ↔
      (previousRunUnclean o.previousExit = true ∨
        o.recoveredAny = true ∨
        o.recoveryFailed = true) := by
  simp [decideStartupRecovery, Bool.or_eq_true, or_assoc]

end Recovery.CrashAwareness
