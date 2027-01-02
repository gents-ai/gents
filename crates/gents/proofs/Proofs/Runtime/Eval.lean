import Mathlib.Data.List.Basic
import Proofs.Session.Request.State
import Proofs.Documents.CollectionAdmission

namespace Eval

/-- Whether an embedded trial may hold a pack's host bash. The trial shares
this host, so its only boundary is the sandbox its commands run in: the subject
opts in, the grant itself asks for workspace-write execution, and the host
enforces that. A contained trial has its container instead. -/
def embeddedHostBashAdmitted
    (subjectOptsIn sandboxEnforced workspaceWriteGrant : Bool) : Bool :=
  subjectOptsIn && sandboxEnforced && workspaceWriteGrant

theorem embedded_bash_needs_an_enforced_sandbox (subjectOptsIn workspaceWriteGrant : Bool) :
    embeddedHostBashAdmitted subjectOptsIn false workspaceWriteGrant = false := by
  simp [embeddedHostBashAdmitted]

theorem embedded_bash_is_never_granted_wider_than_the_workspace
    (subjectOptsIn sandboxEnforced : Bool) :
    embeddedHostBashAdmitted subjectOptsIn sandboxEnforced false = false := by
  simp [embeddedHostBashAdmitted]

/-- Eval evidence may retain backend configuration metadata. Backend auth must
not enter evidence through either a projection or a filter, and other credential
collections remain excluded. DefraDB DID/ACP authorization still governs reads. -/
def documentCaptureAllowed (collection : String) (fields filterFields : List String) : Bool :=
  (!CollectionAdmission.credentialCollections.contains collection || collection == "InferenceBackend") &&
    !(collection == "InferenceBackend" && (fields ++ filterFields).contains "auth")

theorem credential_capture_is_backend (collection : String) (fields filterFields : List String)
    (credential : CollectionAdmission.credentialCollections.contains collection = true)
    (allowed : documentCaptureAllowed collection fields filterFields = true) :
    collection = "InferenceBackend" := by
  have member := List.contains_iff_mem.mp credential
  simp [documentCaptureAllowed, member] at allowed
  exact allowed.1

theorem backend_auth_not_captured (fields filterFields : List String)
    (auth : "auth" ∈ fields ++ filterFields) :
    documentCaptureAllowed "InferenceBackend" fields filterFields = false := by
  have contains : (fields ++ filterFields).contains "auth" = true :=
    List.contains_iff_mem.mpr auth
  rw [documentCaptureAllowed, contains]
  decide

theorem oauth_credentials_not_captured (fields filterFields : List String) :
    documentCaptureAllowed "OAuthCredential" fields filterFields = false := by
  simp [documentCaptureAllowed, CollectionAdmission.credentialCollections]

theorem backend_metadata_captured (fields filterFields : List String)
    (public : "auth" ∉ fields ++ filterFields) :
    documentCaptureAllowed "InferenceBackend" fields filterFields = true := by
  have contains : (fields ++ filterFields).contains "auth" = false := by
    cases h : (fields ++ filterFields).contains "auth" with
    | false => rfl
    | true => exact (public (List.contains_iff_mem.mp h)).elim
  rw [documentCaptureAllowed, contains]
  decide

inductive OutcomeKind where
  | passed | modelAcceptance | deadline | tool | runtime | skippedPrerequisite
  | provider | infrastructure | inconclusive | grader | unknown
  deriving DecidableEq, Repr

namespace OutcomeKind
def toDefraDB : OutcomeKind → String
  | .passed => "passed"
  | .modelAcceptance => "model_acceptance"
  | .deadline => "deadline"
  | .tool => "tool"
  | .runtime => "runtime"
  | .skippedPrerequisite => "skipped_prerequisite"
  | .provider => "provider"
  | .infrastructure => "infrastructure"
  | .inconclusive => "inconclusive"
  | .grader => "grader"
  | .unknown => "unknown"
end OutcomeKind

/-- These are the durable recovery reason and the owned execution errors.
An arbitrary provider or tool message mentioning a lease is not native evidence
of lost execution authority. -/
def executionLeaseFailure (reason : String) : Bool :=
  reason == "execution lease expired" ||
  reason == "execution lease expired or ownership was revoked" ||
  reason == "request execution lease: execution lease expired or ownership was revoked"

structure RequestEvidence where
  state : Option RequestState
  /-- Set only when the stage opted into a wall-clock deadline and the runner
  interrupted the request at it; a stage without one waits for the request's
  own terminal state, so `.deadline` is reachable only through that opt-in. -/
  interruptedOnDeadline : Bool
  toolBudgetExhausted : Bool
  executionLeaseLost : Bool
  inferenceFailed : Bool
  toolFailed : Bool
  deriving DecidableEq, Repr

/-- An interrupt records intent; only an observed durable terminal state is
terminal evidence. A deadline or expired grace cannot supply that state. -/
def observedTerminalState (state : Option RequestState) : Option RequestState :=
  state.filter fun state => decide (HasTerminal.isTerminal state)

theorem observed_terminal_is_durable (state : Option RequestState) (terminal : RequestState)
    (observed : observedTerminalState state = some terminal) : state = some terminal := by
  cases state with
  | none => simp [observedTerminalState] at observed
  | some state =>
    simp only [observedTerminalState, Option.filter] at observed
    split at observed <;> simp_all

theorem nonterminal_is_not_terminal_evidence (state : RequestState)
    (nonterminal : ¬ HasTerminal.isTerminal state) :
    observedTerminalState (some state) = none := by
  simp [observedTerminalState, Option.filter, nonterminal]

theorem observed_terminal_is_terminal (state : Option RequestState) (terminal : RequestState)
    (observed : observedTerminalState state = some terminal) :
    HasTerminal.isTerminal terminal := by
  have durable := observed_terminal_is_durable state terminal observed
  subst state
  by_contra nonterminal
  rw [nonterminal_is_not_terminal_evidence terminal nonterminal] at observed
  contradiction

/-- Native execution leases belong to runtime infrastructure. Their loss alone
does not establish a subject failure. A completed request, an observed stage
deadline, or an explicit tool budget result retains its existing attribution. -/
def classifyRequestOutcome (e : RequestEvidence) : Option OutcomeKind :=
  if e.interruptedOnDeadline then some .deadline
  else if e.state == none then some .infrastructure
  else if e.state == some .completed then none
  else if e.toolBudgetExhausted then some .tool
  else if e.executionLeaseLost then some .infrastructure
  else if e.inferenceFailed && e.toolFailed then some .unknown
  else if e.inferenceFailed then some .provider
  else if e.toolFailed then some .tool
  else match e.state with
    | some .failed | some .interrupted | some .dead | some .superseded => some .runtime
    | _ => some .unknown

theorem lease_loss_is_infrastructure (e : RequestEvidence)
    (deadline : e.interruptedOnDeadline = false)
    (observed : e.state ≠ none)
    (unfinished : e.state ≠ some .completed)
    (budget : e.toolBudgetExhausted = false)
    (lost : e.executionLeaseLost = true) :
    classifyRequestOutcome e = some .infrastructure := by
  simp [classifyRequestOutcome, deadline, observed, unfinished, budget, lost]

theorem completed_request_is_accepted (e : RequestEvidence)
    (deadline : e.interruptedOnDeadline = false)
    (completed : e.state = some .completed) : classifyRequestOutcome e = none := by
  simp [classifyRequestOutcome, deadline, completed]

theorem missing_terminal_evidence_is_infrastructure (e : RequestEvidence)
    (deadline : e.interruptedOnDeadline = false)
    (unobserved : e.state = none) : classifyRequestOutcome e = some .infrastructure := by
  simp [classifyRequestOutcome, deadline, unobserved]

theorem observed_deadline_is_a_deadline (e : RequestEvidence)
    (deadline : e.interruptedOnDeadline = true) :
    classifyRequestOutcome e = some .deadline := by
  simp [classifyRequestOutcome, deadline]

theorem exhausted_tool_budget_is_a_tool_failure (e : RequestEvidence)
    (deadline : e.interruptedOnDeadline = false)
    (observed : e.state ≠ none)
    (unfinished : e.state ≠ some .completed)
    (budget : e.toolBudgetExhausted = true) :
    classifyRequestOutcome e = some .tool := by
  simp [classifyRequestOutcome, deadline, observed, unfinished, budget]

def allKinds : List OutcomeKind :=
  [.passed, .modelAcceptance, .deadline, .tool, .runtime, .skippedPrerequisite,
   .provider, .infrastructure, .inconclusive, .grader, .unknown]

inductive ProviderReason where
  | rejected | unavailable
  deriving DecidableEq, Repr

namespace ProviderReason
def toDefraDB : ProviderReason → String
  | .rejected => "rejected"
  | .unavailable => "unavailable"
end ProviderReason

def allReasons : List ProviderReason := [.rejected, .unavailable]

inductive EvidenceClass where
  | pass | fail | notEvidence | unknown
  deriving DecidableEq, Repr

namespace EvidenceClass
def toDefraDB : EvidenceClass → String
  | .pass => "pass"
  | .fail => "fail"
  | .notEvidence => "not_evidence"
  | .unknown => "unknown"
end EvidenceClass

def allClasses : List EvidenceClass := [.pass, .fail, .notEvidence, .unknown]

def classify : OutcomeKind → Option ProviderReason → EvidenceClass
  | .passed, _ => .pass
  | .modelAcceptance, _ => .fail
  | .deadline, _ => .fail
  | .tool, _ => .fail
  | .runtime, _ => .fail
  | .skippedPrerequisite, _ => .fail
  | .provider, some .rejected => .fail
  | .provider, some .unavailable => .notEvidence
  | .provider, none => .unknown
  | .infrastructure, _ => .notEvidence
  | .inconclusive, _ => .unknown
  | .grader, _ => .unknown
  | .unknown, _ => .unknown

def subjectCausable : OutcomeKind → Option ProviderReason → Bool
  | .modelAcceptance, _ => true
  | .deadline, _ => true
  | .tool, _ => true
  | .runtime, _ => true
  | .skippedPrerequisite, _ => true
  | .provider, some .rejected => true
  | _, _ => false

theorem subject_causable_is_never_excluded (k : OutcomeKind) (r : Option ProviderReason)
    (h : subjectCausable k r = true) : classify k r ≠ .notEvidence := by
  cases k <;> cases r <;> simp_all [subjectCausable, classify]
  all_goals (rename_i reason; cases reason <;> simp_all [subjectCausable, classify])

theorem subject_causable_fails (k : OutcomeKind) (r : Option ProviderReason)
    (h : subjectCausable k r = true) : classify k r = .fail := by
  cases k <;> cases r <;> simp_all [subjectCausable, classify]
  all_goals (rename_i reason; cases reason <;> simp_all [subjectCausable, classify])

theorem only_passed_passes (k : OutcomeKind) (r : Option ProviderReason) :
    classify k r = .pass ↔ k = .passed := by
  cases k <;> cases r <;> simp [classify]
  all_goals (rename_i reason; cases reason <;> simp [classify])

inductive CaseClass where
  | scored | unknown | notEvidence
  deriving DecidableEq, Repr

namespace CaseClass
def rank : CaseClass → Nat
  | .scored => 0
  | .unknown => 1
  | .notEvidence => 2
end CaseClass

def caseClass (verdicts : List EvidenceClass) : CaseClass :=
  if verdicts.any (· == .notEvidence) then .notEvidence
  else if verdicts.any (· == .unknown) then .unknown
  else .scored

theorem caseClass_cons_rank (v : EvidenceClass) (vs : List EvidenceClass) :
    (caseClass vs).rank ≤ (caseClass (v :: vs)).rank := by
  cases v <;> simp only [caseClass, List.any_cons] <;>
    (split <;> (try split) <;> (try split) <;> simp_all [CaseClass.rank])

theorem caseClass_nil : caseClass [] = .scored := by
  simp [caseClass]

def storedScore (kind : OutcomeKind) (reason : Option ProviderReason) (score : Option Nat) :
    Option Nat :=
  match classify kind reason with
  | .notEvidence | .unknown => none
  | _ => score

inductive ReasonRecord where
  | absent | recorded
  deriving DecidableEq, Repr

def recordedReason : Option ProviderReason → ReasonRecord
  | none => .absent
  | some _ => .recorded

theorem a_non_evidence_verdict_stores_a_null_score (kind : OutcomeKind)
    (reason : Option ProviderReason) (score : Option Nat)
    (nonEvidence : classify kind reason = .notEvidence) :
    storedScore kind reason score = none := by
  simp [storedScore, nonEvidence]

/-- A Trigger's `last_status` after a fire that wrote no request, or a delivered
`CallbackInvocation` that is final (`invocation_is_final`) in `failed` (once the
callback owner will not retry it) or `denied`. External premise: `unacknowledged`
is written by the trigger engine when a fire's result never reached its
acknowledgment channel, so the runtime lost the fire; `error` and
`budget_exhausted` are the fire's own result, decided by the Trigger, Task, or
CallbackBinding/Callback the subject configured (a retryable `failed` plugin
callback stays in `.wait` until retries succeed or are exhausted). -/
inductive FireFailure where
  | error | budgetExhausted | unacknowledged
  deriving DecidableEq, Repr

/-- Failed fires observed since a stage began. A fire the configuration made
fail is the subject's; a fire the runtime lost is not evidence, unless a fire
the configuration made fail sits beside it. -/
def fireFailureKind (failures : List FireFailure) : Option OutcomeKind :=
  if failures.any (· != .unacknowledged) then some .runtime
  else if failures.isEmpty then none
  else some .infrastructure

structure StageFailure where
  kind : OutcomeKind
  providerReason : Option ProviderReason
  deriving DecidableEq, Repr

namespace StageFailure
def evidenceClass (failure : StageFailure) : EvidenceClass :=
  classify failure.kind failure.providerReason
end StageFailure

/-- How a stage ends once its request's outcome is known: its recorded failure, or none
when it passed. `harnessBackend` holds when the failed request targeted the trial's
frozen harness `InferenceBackend` and that backend was not mutated or removed by the
subject; `endedByBackend` holds when the backend ended the request; `request` is the
outcome of the stage's request (for a seed stage, the kind `seedStep` failed it with),
none when the request was accepted; `stated` is the reason read from the provider's
wording; `triggersRead` holds when the trial's trigger record could be read, and
`failures` are the fires it records as failed since the stage began.

The request's own outcome decides first. External premise: the backend ends a request in
two ways. The runtime parks a request in `waiting_for_backend` only after its completion
loop spent the transport retry budget (`LoopVerdict::BackendUnavailable`), and the runner
interrupts a request it finds parked. Inference admission ends every call of a backend it
no longer serves with the recorded reason `BackendGone`. When `harnessBackend` holds,
either ends the request whatever the subject did, so a provider failure, alone or beside
a failed tool call, is the provider being unavailable whatever its wording. When
`harnessBackend` is false (the subject pointed the request at a backend it created or
mutated/deleted the frozen backend), a provider failure or backend-ended unknown failure
is the subject's `.runtime` failure, never `.notEvidence` or `.unknown`. A deadline, a
tool failure, a runtime failure, an infrastructure failure and the subject's own failure
keep their attribution.

An accepted request still fails when a trigger fire since the stage began failed, and an
unreadable trigger record leaves nothing known. -/
def stageOutcome (harnessBackend endedByBackend : Bool) (request : Option OutcomeKind)
    (stated : Option ProviderReason) (triggersRead : Bool) (failures : List FireFailure) :
    Option StageFailure :=
  match request with
  | some kind =>
    if !harnessBackend &&
        (kind == .provider || (endedByBackend && kind == .unknown)) then
      some ⟨.runtime, none⟩
    else if endedByBackend && (kind == .provider || kind == .unknown) then
      some ⟨.provider, some .unavailable⟩
    else some ⟨kind, if kind == .provider then stated else none⟩
  | none =>
    (if triggersRead then fireFailureKind failures else some .infrastructure).map
      fun kind => ⟨kind, none⟩

theorem a_request_the_backend_ended_is_not_evidence (kind : OutcomeKind)
    (stated : Option ProviderReason) (triggersRead : Bool) (failures : List FireFailure)
    (provider : kind = .provider ∨ kind = .unknown) :
    (stageOutcome true true (some kind) stated triggersRead failures).map
      StageFailure.evidenceClass = some .notEvidence := by
  rcases provider with rfl | rfl <;> simp [stageOutcome, StageFailure.evidenceClass, classify]

theorem a_subject_backend_failure_is_the_subjects (endedByBackend : Bool) (kind : OutcomeKind)
    (stated : Option ProviderReason) (triggersRead : Bool) (failures : List FireFailure)
    (provider : kind = .provider ∨ (endedByBackend = true ∧ kind = .unknown)) :
    stageOutcome false endedByBackend (some kind) stated triggersRead failures =
      some ⟨.runtime, none⟩ ∧
    subjectCausable .runtime none = true := by
  rcases provider with rfl | ⟨rfl, rfl⟩ <;> simp [stageOutcome, subjectCausable]

theorem the_backend_keeps_every_other_attribution (harnessBackend parked : Bool) (kind : OutcomeKind)
    (stated : Option ProviderReason) (triggersRead : Bool) (failures : List FireFailure)
    (other : kind ≠ .provider ∧ kind ≠ .unknown) :
    stageOutcome harnessBackend parked (some kind) stated triggersRead failures =
      some ⟨kind, none⟩ := by
  cases harnessBackend <;> cases parked <;> cases kind <;> simp_all [stageOutcome]

theorem an_accepted_request_records_no_failure (harnessBackend parked : Bool)
    (stated : Option ProviderReason) :
    stageOutcome harnessBackend parked none stated true [] = none := by
  simp [stageOutcome, fireFailureKind]

theorem a_failed_fire_fails_an_accepted_request (harnessBackend parked : Bool)
    (stated : Option ProviderReason) (failures : List FireFailure) (kind : OutcomeKind)
    (failed : fireFailureKind failures = some kind) :
    stageOutcome harnessBackend parked none stated true failures = some ⟨kind, none⟩ := by
  simp [stageOutcome, failed]

/-- One observation of a seed stage after its document was written.
`expectFire` is the case's premise: the subject was asked to build an
automation the seed fires (`true`), or one that must skip it (`false`).
`observable` holds while the trial runtime runs and every read succeeds.
`fired` holds once a request names the seed as its `caused_by_source_doc_id`.
`failures` are the failed fires recorded for the seed since the stage began.
`quiet` holds once every request of the home has been terminal, and no request
was added, for the settle period. `windowEnded` holds once the stage's deadline,
or the default fire window, has passed since the seed was written. -/
structure SeedObservation where
  expectFire : Bool
  observable : Bool
  fired : Bool
  failures : List FireFailure
  quiet : Bool
  windowEnded : Bool
  deriving DecidableEq, Repr

inductive SeedAction where
  | wait | observe | pass | fail
  deriving DecidableEq, Repr

/-- `kind` is present exactly when `action` is `fail`. -/
structure SeedStep where
  action : SeedAction
  kind : Option OutcomeKind
  deriving DecidableEq, Repr

def SeedStep.failed (kind : OutcomeKind) : SeedStep := ⟨.fail, some kind⟩
def SeedStep.just (action : SeedAction) : SeedStep := ⟨action, none⟩

/-- A seed nothing fired for, in a runtime that kept running and could be
read, is the subject's: either it built no automation the seed reaches, or the
automation it built skipped the seed. A seed that must be skipped passes only
once the home is quiet; a window that ends first leaves it undecided. -/
def seedStep (o : SeedObservation) : SeedStep :=
  if !o.observable then .failed .infrastructure
  else if o.fired then
    if o.expectFire then .just .observe else .failed .modelAcceptance
  else match fireFailureKind o.failures with
    | some kind => .failed kind
    | none =>
      if o.expectFire then
        if o.windowEnded then .failed .modelAcceptance else .just .wait
      else if o.quiet then .just .pass
      else if o.windowEnded then .failed .inconclusive
      else .just .wait

theorem seed_step_fails_with_a_kind (o : SeedObservation) :
    (seedStep o).action = .fail ↔ (seedStep o).kind.isSome := by
  unfold seedStep fireFailureKind
  repeat' split
  all_goals simp_all [SeedStep.failed, SeedStep.just]

theorem an_unfired_seed_is_the_subjects_failure (o : SeedObservation)
    (expected : o.expectFire = true) (observable : o.observable = true)
    (unfired : o.fired = false) (clean : o.failures = []) (ended : o.windowEnded = true) :
    seedStep o = .failed .modelAcceptance ∧ classify .modelAcceptance none = .fail := by
  simp [seedStep, fireFailureKind, expected, observable, unfired, clean, ended, classify]

theorem an_unobservable_seed_is_not_evidence (o : SeedObservation)
    (lost : o.observable = false) :
    seedStep o = .failed .infrastructure ∧ classify .infrastructure none = .notEvidence := by
  simp [seedStep, lost, classify]

theorem fire_failure_kind_none_is_empty (failures : List FireFailure)
    (clean : fireFailureKind failures = none) : failures = [] := by
  unfold fireFailureKind at clean
  split at clean
  · simp at clean
  · split at clean
    · simp_all
    · simp at clean

theorem a_skipped_seed_passes_only_unfired_and_quiet (o : SeedObservation)
    (passed : (seedStep o).action = .pass) :
    o.expectFire = false ∧ o.observable = true ∧ o.fired = false ∧ o.failures = [] ∧
      o.quiet = true := by
  unfold seedStep at passed
  split at passed
  · simp [SeedStep.failed] at passed
  · split at passed
    · split at passed <;> simp [SeedStep.failed, SeedStep.just] at passed
    · split at passed
      · simp [SeedStep.failed] at passed
      · rename_i clean
        have empty := fire_failure_kind_none_is_empty _ clean
        split at passed
        · split at passed <;> simp [SeedStep.failed, SeedStep.just] at passed
        · split at passed
          · simp_all
          · split at passed <;> simp [SeedStep.failed, SeedStep.just] at passed

theorem a_seed_that_must_be_skipped_fails_when_it_fires (o : SeedObservation)
    (skipped : o.expectFire = false) (observable : o.observable = true)
    (fired : o.fired = true) :
    seedStep o = .failed .modelAcceptance := by
  simp [seedStep, skipped, observable, fired]

theorem a_failed_fire_is_never_a_pass (failures : List FireFailure) (kind : OutcomeKind)
    (failed : fireFailureKind failures = some kind) : classify kind none ≠ .pass := by
  unfold fireFailureKind at failed
  repeat' split at failed
  all_goals simp_all [classify]
  all_goals (subst failed; simp [classify])

theorem a_runtime_lost_fire_beside_a_configured_failure_is_the_subjects
    (rest : List FireFailure) :
    fireFailureKind (.unacknowledged :: .error :: rest) = some .runtime := by
  simp [fireFailureKind]

/-- A request in the trial home, as a stage's `runs` capture reads it:
`trigger` is its `caused_by_trigger_id`, `source` its `caused_by_source_doc_id`,
`watched` the `source_collection` of the `TriggerFire` that wrote it, and
`priorToStage` whether it existed before the capturing stage began. -/
structure FiredRun where
  trigger : Option String
  watched : Option String
  source : Option String
  priorToStage : Bool
  deriving DecidableEq, Repr

/-- A `runs` capture's selectors; each one given narrows the runs. -/
structure RunSelector where
  trigger : Option String
  collection : Option String
  ofSeed : Bool
  deriving DecidableEq, Repr

/-- A stage's `runs` capture addresses the trigger-fired requests that came
into being while the stage ran, whoever started them: a chain's later link, a
grouped run, a run routed into a continuing session. `ofSeed` keeps the runs
the stage's own seed document caused. -/
def runAddressed (selector : RunSelector) (seed : Option String) (run : FiredRun) : Bool :=
  run.trigger.isSome && !run.priorToStage &&
    selector.trigger.all (fun trigger => run.trigger == some trigger) &&
    selector.collection.all (fun collection => run.watched == some collection) &&
    (!selector.ofSeed || (seed.isSome && run.source == seed))

theorem an_addressed_run_was_fired_during_the_stage (selector : RunSelector)
    (seed : Option String) (run : FiredRun) (addressed : runAddressed selector seed run = true) :
    run.trigger.isSome ∧ run.priorToStage = false := by
  simp only [runAddressed, Bool.and_eq_true, Bool.not_eq_true'] at addressed
  exact ⟨addressed.1.1.1.1, addressed.1.1.1.2⟩

theorem runs_of_no_seed_are_none (selector : RunSelector) (run : FiredRun)
    (ofSeed : selector.ofSeed = true) : runAddressed selector none run = false := by
  simp [runAddressed, ofSeed]
/-- The failures that decide whether an attempt is evidence: a stage skipped because an
earlier one failed says nothing of its own. -/
def decidingFailures (stages : List (Option StageFailure)) : List StageFailure :=
  stages.filterMap fun stage => stage.filter (·.kind != .skippedPrerequisite)

/-- An attempt is run again only when no stage of it was accepted or failed on its own,
or when every stage that failed on its own did so for the provider being unavailable or
the harness failing. The report already leaves such an attempt out of the score, so
nothing counted is replaced. One stage failing for any other reason (the subject's, the
grader's, an unattributed one) keeps the attempt. -/
def attemptRetryable (stages : List (Option StageFailure)) : Bool :=
  (stages.all (·.isSome) || !(decidingFailures stages).isEmpty) &&
    (decidingFailures stages).all (·.evidenceClass == .notEvidence)

theorem a_retried_attempt_holds_no_other_failure (stages : List (Option StageFailure))
    (failure : StageFailure) (retryable : attemptRetryable stages = true)
    (recorded : some failure ∈ stages) (ran : failure.kind ≠ .skippedPrerequisite) :
    failure.evidenceClass = .notEvidence := by
  simp only [attemptRetryable, Bool.and_eq_true, List.all_eq_true] at retryable
  have deciding : failure ∈ decidingFailures stages :=
    List.mem_filterMap.mpr ⟨some failure, recorded, by simp [Option.filter, ran]⟩
  simpa using retryable.2 failure deciding

theorem a_subject_failure_is_never_retried (stages : List (Option StageFailure))
    (failure : StageFailure) (recorded : some failure ∈ stages)
    (ran : failure.kind ≠ .skippedPrerequisite)
    (subject : subjectCausable failure.kind failure.providerReason = true) :
    attemptRetryable stages = false := by
  cases retryable : attemptRetryable stages with
  | false => rfl
  | true =>
    have excluded := a_retried_attempt_holds_no_other_failure stages failure retryable recorded ran
    exact (subject_causable_is_never_excluded failure.kind failure.providerReason subject
      excluded).elim

theorem a_passing_attempt_is_never_retried (stages : List (Option StageFailure))
    (ran : stages ≠ []) (passed : ∀ stage ∈ stages, stage = none) :
    attemptRetryable stages = false := by
  have none : decidingFailures stages = [] := by
    simp only [decidingFailures, List.filterMap_eq_nil_iff]
    intro stage member
    simp [passed stage member]
  cases stages with
  | nil => contradiction
  | cons stage rest =>
    have head : stage = Option.none := passed stage (List.mem_cons_self _ _)
    subst head
    simp [attemptRetryable, none]

structure SlotAttempts where
  /-- Whether the completed attempt with the highest number is retryable; absent when no
  attempt completed. -/
  latestRetryable : Option Bool
  retryable : Nat
  abandoned : Nat
  deriving DecidableEq, Repr

/-- A slot is attempted again while its latest completed attempt is not evidence, at
most `maxInfraRetries` times after the first, and while fewer than `maxAbandoned` of its
attempts were left without a completion. -/
def slotOwesAttempt (maxInfraRetries maxAbandoned : Nat) (slot : SlotAttempts) : Bool :=
  slot.latestRetryable != some false && decide (slot.retryable ≤ maxInfraRetries) &&
    decide (slot.abandoned < maxAbandoned)

theorem a_graded_slot_is_never_attempted_again (maxInfraRetries maxAbandoned : Nat)
    (slot : SlotAttempts) (graded : slot.latestRetryable = some false) :
    slotOwesAttempt maxInfraRetries maxAbandoned slot = false := by
  simp [slotOwesAttempt, graded]

theorem retries_are_bounded (maxInfraRetries maxAbandoned : Nat) (slot : SlotAttempts)
    (owed : slotOwesAttempt maxInfraRetries maxAbandoned slot = true) :
    slot.retryable ≤ maxInfraRetries ∧ slot.abandoned < maxAbandoned := by
  simp only [slotOwesAttempt, Bool.and_eq_true, decide_eq_true_eq] at owed
  exact ⟨owed.1.2, owed.2⟩

inductive OutageStep where
  | admit | wait | stop
  deriving DecidableEq, Repr

namespace OutageStep
def toDefraDB : OutageStep → String
  | .admit => "admit"
  | .wait => "wait"
  | .stop => "stop"
end OutageStep

/-- Before a trial is admitted after an attempt that was not evidence, the runner asks
whether the provider answers. It admits the trial once it does, waits while the outage
is younger than the limit, and stops the run at the limit. -/
def outageStep (providerAnswers : Bool) (waitedSecs limitSecs : Nat) : OutageStep :=
  if providerAnswers then .admit
  else if waitedSecs < limitSecs then .wait
  else .stop

theorem an_answering_provider_admits (waitedSecs limitSecs : Nat) :
    outageStep true waitedSecs limitSecs = .admit := by
  simp [outageStep]

theorem an_outage_wait_is_bounded (waitedSecs limitSecs : Nat)
    (waiting : outageStep false waitedSecs limitSecs = .wait) : waitedSecs < limitSecs := by
  simp only [outageStep] at waiting
  split at waiting <;> simp_all

/-- The breaker counts attempts in a row that were not evidence although the provider
answered afterwards: a harness that cannot run trials. An attempt lost to a provider
that does not answer is the outage's, which `outageStep` bounds, and leaves the count. -/
def breakerCount (consecutive : Nat) (retryable providerAnswers : Bool) : Nat :=
  if !retryable then 0
  else if providerAnswers then consecutive + 1
  else consecutive

theorem evidence_resets_the_breaker (consecutive : Nat) (providerAnswers : Bool) :
    breakerCount consecutive false providerAnswers = 0 := by
  simp [breakerCount]

theorem an_outage_never_advances_the_breaker (consecutive : Nat) (retryable : Bool) :
    breakerCount consecutive retryable false ≤ consecutive := by
  cases retryable <;> simp [breakerCount]

/-- A seed nothing fired for, in a trial runtime that kept running and could be read,
fails its stage as the subject's whatever else the stage observed, so its attempt is
graded and never run again. -/
theorem an_unfired_seed_is_never_retried (o : SeedObservation) (harnessBackend endedByBackend : Bool)
    (stated : Option ProviderReason) (triggersRead : Bool) (failures : List FireFailure)
    (stages : List (Option StageFailure))
    (expected : o.expectFire = true) (observable : o.observable = true)
    (unfired : o.fired = false) (clean : o.failures = []) (ended : o.windowEnded = true)
    (recorded :
      stageOutcome harnessBackend endedByBackend (seedStep o).kind stated triggersRead failures ∈
        stages) :
    attemptRetryable stages = false := by
  have step := (an_unfired_seed_is_the_subjects_failure o expected observable unfired clean
    ended).1
  have outcome : stageOutcome harnessBackend endedByBackend (seedStep o).kind stated triggersRead
      failures = some ⟨.modelAcceptance, none⟩ := by
    rw [step]
    cases harnessBackend <;> cases endedByBackend <;> simp [SeedStep.failed, stageOutcome]
  rw [outcome] at recorded
  exact a_subject_failure_is_never_retried stages ⟨.modelAcceptance, none⟩ recorded
    (by decide) (by decide)

/-- A stage whose frozen harness backend ended the request, beside stages that passed or
were skipped because of it, leaves its attempt out of the score, so the attempt is run
again. -/
theorem a_provider_ended_attempt_is_retried (kind : OutcomeKind)
    (stated : Option ProviderReason) (triggersRead : Bool) (failures : List FireFailure)
    (rest : List (Option StageFailure)) (provider : kind = .provider ∨ kind = .unknown)
    (others : ∀ stage ∈ rest, stage.all (·.kind == .skippedPrerequisite)) :
    attemptRetryable (stageOutcome true true (some kind) stated triggersRead failures :: rest) =
      true := by
  have ended : stageOutcome true true (some kind) stated triggersRead failures =
      some ⟨.provider, some .unavailable⟩ := by
    rcases provider with rfl | rfl <;> simp [stageOutcome]
  have quiet : decidingFailures rest = [] := by
    simp only [decidingFailures, List.filterMap_eq_nil_iff]
    intro stage member
    cases stage with
    | none => rfl
    | some failure =>
      have skipped : failure.kind = .skippedPrerequisite := by
        simpa using others (some failure) member
      simp [Option.filter, skipped]
  have deciding : decidingFailures (some ⟨.provider, some .unavailable⟩ :: rest) =
      [⟨.provider, some .unavailable⟩] := by
    unfold decidingFailures at quiet ⊢
    rw [List.filterMap_cons, quiet]
    rfl
  rw [ended]
  simp [attemptRetryable, deciding, StageFailure.evidenceClass, classify]

/-- A stage that failed on a subject-created or subject-mutated backend is graded as
the subject's `.runtime` failure and never retried. -/
theorem a_subject_backend_failure_is_never_retried (endedByBackend : Bool) (kind : OutcomeKind)
    (stated : Option ProviderReason) (triggersRead : Bool) (failures : List FireFailure)
    (stages : List (Option StageFailure))
    (provider : kind = .provider ∨ (endedByBackend = true ∧ kind = .unknown))
    (recorded :
      stageOutcome false endedByBackend (some kind) stated triggersRead failures ∈ stages) :
    attemptRetryable stages = false := by
  have outcome := (a_subject_backend_failure_is_the_subjects endedByBackend kind stated
    triggersRead failures provider).1
  rw [outcome] at recorded
  exact a_subject_failure_is_never_retried stages ⟨.runtime, none⟩ recorded
    (by decide) (by decide)

structure SeedDriftInput where
  seenPromptStage : Bool
  hasSeed : Bool
  isHarnessAction : Bool
  hasAcceptanceCheck : Bool
  hasDevelopmentCheck : Bool
  stageFailed : Bool
  developmentFailed : Bool
  deriving DecidableEq, Repr

/-- A pre-prompt fixture-seed stage (non-harness, with only development checks
and no acceptance checks) runs fixture setup before the subject is ever
prompted. External premise: when its request completed (`!stageFailed`) yet a
development check failed with `EvidenceClass.fail`, the fixture world drifted
before the subject ran (e.g. a pre-installed fixture clerk failed to write the
expected seed symptom); voiding the stage as `.infrastructure` (`.notEvidence`)
stops later stages and retries the slot instead of scoring the subject 0 on a
broken fixture world. When fixture clerks share the trial's model, repeated
drift still advances `breakerCount` and consumes `maxInfraRetries` rather than
silently hiding systemic instability. Prompt stages, post-prompt seed stages,
harness actions, and stages with acceptance checks keep their ordinary outcome. -/
def seedDriftOutcome (i : SeedDriftInput) : Option OutcomeKind :=
  if !i.seenPromptStage && i.hasSeed && !i.isHarnessAction &&
      !i.hasAcceptanceCheck && i.hasDevelopmentCheck &&
      !i.stageFailed && i.developmentFailed then
    some .infrastructure
  else
    none

theorem prompt_stage_never_drifts (i : SeedDriftInput) (prompt : i.hasSeed = false) :
    seedDriftOutcome i = none := by
  simp [seedDriftOutcome, prompt]

theorem post_prompt_seed_never_drifts (i : SeedDriftInput) (after : i.seenPromptStage = true) :
    seedDriftOutcome i = none := by
  simp [seedDriftOutcome, after]

theorem acceptance_stage_never_drifts (i : SeedDriftInput)
    (acceptance : i.hasAcceptanceCheck = true) :
    seedDriftOutcome i = none := by
  simp [seedDriftOutcome, acceptance]

theorem harness_action_never_drifts (i : SeedDriftInput)
    (harness : i.isHarnessAction = true) :
    seedDriftOutcome i = none := by
  simp [seedDriftOutcome, harness]

theorem seed_drift_is_not_evidence (i : SeedDriftInput) (kind : OutcomeKind)
    (drifted : seedDriftOutcome i = some kind) :
    classify kind none = .notEvidence := by
  unfold seedDriftOutcome at drifted
  split at drifted
  · injection drifted with h
    subst h
    rfl
  · simp at drifted

/-- Outcome when a seed stage's live collection schema is incompatible with the
trial's authored fixture contract (missing collection after a prompt, missing
or incompatible required field, changed policy, or unsupported derived/signing
shape). Before any prompt stage has run (`seenPromptStage = false`), the
subject could not have altered the schema, so the defect is `.infrastructure`
(`.notEvidence`). After a prompt stage (`seenPromptStage = true`), the subject
broke or omitted the expected schema, so it is `.modelAcceptance` (`.fail`). -/
def seedSchemaIncompatibleOutcome (seenPromptStage : Bool) : OutcomeKind :=
  if seenPromptStage then .modelAcceptance else .infrastructure

theorem pre_prompt_schema_incompatibility_is_not_evidence :
    classify (seedSchemaIncompatibleOutcome false) none = .notEvidence := by decide

theorem post_prompt_schema_incompatibility_is_subject_failure :
    classify (seedSchemaIncompatibleOutcome true) none = .fail := by decide

/-- How an unrun (or post-drift) stage is graded when no evidence was recorded
for it. When no stage of the trial ran (`observedNothing`), every stage is
`.infrastructure`. When an earlier stage without scored acceptance checks
failed with a `.notEvidence` outcome (`priorUnscoredNotEvidence`), later
stages inherit that `.notEvidence` outcome rather than `.skippedPrerequisite`
(`.fail`), so a retryable `.notEvidence` attempt never scores 0. Otherwise an
unrun stage is `.skippedPrerequisite`. -/
def unrunStageOutcome (observedNothing : Bool)
    (priorUnscoredNotEvidence : Option OutcomeKind) : OutcomeKind :=
  if observedNothing then .infrastructure
  else match priorUnscoredNotEvidence with
    | some kind => kind
    | none => .skippedPrerequisite

theorem unrun_after_unscored_not_evidence_is_not_evidence (kind : OutcomeKind)
    (reason : Option ProviderReason) (nonEvidence : classify kind reason = .notEvidence) :
    classify (unrunStageOutcome false (some kind)) reason = .notEvidence := by
  simpa [unrunStageOutcome] using nonEvidence

theorem unrun_after_subject_failure_is_skipped_prerequisite :
    unrunStageOutcome false none = .skippedPrerequisite := by
  rfl

/-- Availability of the local target `Agent` of a trial `AgentRequest` when
quiescence is observed through the trial's `ConfigAccess`.
- `enabled`: the target `Agent` document is visible on the trial node with `enabled != false`.
- `disabledOrMissing`: the request belongs to the trial node and names a concrete
  `agent_did` whose `Agent` document is disabled (`enabled == false`), deleted, or not
  visible to the trial's observer `ConfigAccess` (under the ACP policy, the trial operator
  User reads every `Agent` created on its node, including Agent-signed ones).
- `unknown`: a synced remote peer request (`request.node_did != scope.node_did`) or an
  untargeted request (`agent_did` absent); quiescence cannot conclude the target agent is
  unrunnable and fails closed. -/
inductive TargetAgentAvailability where
  | enabled
  | disabledOrMissing
  | unknown
  deriving DecidableEq, Repr

/-- Wire-level `AgentRequest.lifecycle_state` observed during trial quiescence checks.
`unparsed` covers absent or unrecognized wire strings and fails closed. -/
inductive QuiescenceRequestState where
  | workspaceBindingPending
  | pending
  | claimed
  | processing
  | waitingForBackend
  | resumingBackend
  | completed
  | failed
  | superseded
  | dead
  | interrupted
  | unparsed
  deriving DecidableEq, Repr

def QuiescenceRequestState.ofOption : Option RequestState → QuiescenceRequestState
  | some .workspaceBindingPending => .workspaceBindingPending
  | some .pending => .pending
  | some .claimed => .claimed
  | some .processing => .processing
  | some .waitingForBackend => .waitingForBackend
  | some .resumingBackend => .resumingBackend
  | some .completed => .completed
  | some .failed => .failed
  | some .superseded => .superseded
  | some .dead => .dead
  | some .interrupted => .interrupted
  | none => .unparsed

/-- Whether a causally owned trial `AgentRequest` still represents active or claimable
work that blocks trial quiescence (`settle_trial` and `expect_fire: false` quiet checks).

External premise: the runtime's router and watcher never claim a pre-claim (`pending` or
`workspaceBindingPending`) request whose target `Agent` on the node is disabled
(`enabled == false`) or deleted (`DocumentRuntimeView` drops inactive agents,
`attach_watcher_identities` skips `AgentDisabled`, and unknown agents stay `pending`
without falling back to the default agent). Already-claimed requests (`claimed`,
`processing`, `waitingForBackend`, `resumingBackend`) remain in flight until terminal
even if the `Agent` document changes concurrently; remote or untargeted requests
(`unknown`) and unparseable states (`unparsed`) fail closed and continue blocking
quiescence. -/
def requestBlocksQuiescence (state : QuiescenceRequestState)
    (targetAgent : TargetAgentAvailability) : Bool :=
  match state with
  | .completed | .failed | .superseded | .dead | .interrupted => false
  | .workspaceBindingPending | .pending => targetAgent != .disabledOrMissing
  | .claimed | .processing | .waitingForBackend | .resumingBackend | .unparsed => true

theorem terminal_request_never_blocks_quiescence (s : RequestState)
    (targetAgent : TargetAgentAvailability) (h : HasTerminal.isTerminal s) :
    requestBlocksQuiescence (QuiescenceRequestState.ofOption (some s)) targetAgent = false := by
  rcases h with rfl | rfl | rfl | rfl | rfl <;> rfl

theorem orphaned_preclaim_never_blocks_quiescence (state : QuiescenceRequestState)
    (h : state = .pending ∨ state = .workspaceBindingPending) :
    requestBlocksQuiescence state .disabledOrMissing = false := by
  rcases h with rfl | rfl <;> rfl

theorem claimable_preclaim_blocks_quiescence (state : QuiescenceRequestState)
    (targetAgent : TargetAgentAvailability)
    (h_state : state = .pending ∨ state = .workspaceBindingPending)
    (h_target : targetAgent ≠ .disabledOrMissing) :
    requestBlocksQuiescence state targetAgent = true := by
  rcases h_state with rfl | rfl <;> cases targetAgent <;> simp_all [requestBlocksQuiescence]

theorem in_flight_request_always_blocks_quiescence (state : QuiescenceRequestState)
    (targetAgent : TargetAgentAvailability)
    (h : state = .claimed ∨ state = .processing ∨ state = .waitingForBackend ∨
      state = .resumingBackend) :
    requestBlocksQuiescence state targetAgent = true := by
  rcases h with rfl | rfl | rfl | rfl <;> rfl

theorem unparsed_state_blocks_quiescence (targetAgent : TargetAgentAvailability) :
    requestBlocksQuiescence .unparsed targetAgent = true := by
  rfl

/-- Which quiescence quiet-window tier `settle_trial` must observe once every
claimable or in-flight trial request is terminal. -/
inductive QuiescenceWindow where
  | immediate
  | fastEvent
  | full
  deriving DecidableEq, Repr

/-- Pure decision for `settle_trial`'s quiet window given whether the async-source
snapshot was readable (`observable`), whether any fast event-driven source
(`EventSource` or enabled non-schedule `Trigger`) is present (`hasFastEventSource`),
and whether any slow-poll or long-running async source (`Goal`, `Schedule`,
schedule `Trigger`, `CallbackBinding`, `CallbackInvocation`, `CommandTaskRun`,
`OwedDelivery`, or undelivered background `AgentToolCall`) is present
(`hasSlowAsyncSource`).

External premise: `EventSource` rescan runs every `EVENT_SOURCE_RESCAN_INTERVAL`
(5 s), so 15 s (3x rescan) covers fast event-driven fires; slow-poll or
long-running automation (30 s goal, schedule, callback, command-task,
owed-delivery, and background tool polls) and unreadable snapshots fail closed
to the full 60 s window. -/
def settleQuietWindow (observable : Bool) (hasFastEventSource : Bool)
    (hasSlowAsyncSource : Bool) : QuiescenceWindow :=
  if !observable || hasSlowAsyncSource then
    .full
  else if hasFastEventSource then
    .fastEvent
  else
    .immediate

theorem unreadable_async_sources_fail_closed (fast slow : Bool) :
    settleQuietWindow false fast slow = .full := by
  rfl

theorem slow_async_source_always_uses_full_window (obs fast : Bool) :
    settleQuietWindow obs fast true = .full := by
  cases obs <;> rfl

theorem fast_event_only_uses_fast_window :
    settleQuietWindow true true false = .fastEvent := by
  rfl

theorem no_async_sources_settles_immediately :
    settleQuietWindow true false false = .immediate := by
  rfl

/-- How the trial runner finalizes one trial attempt given whether the enclosing run was
cancelled (`runCancelled`), whether this trial exceeded its host `--trial-timeout`
(`trialTimedOut`), and whether the executor's returned evidence already contains a
decided subject failure (`hasDecidedSubjectFailure`, not caused by the timeout cancel).

- `abandonForResume`: the enclosing run was cancelled; leave the trial row open for
  `eval resume` without spending a retry. Run cancellation always takes precedence over a
  per-trial timeout.
- `recordTimeoutNotEvidence`: the run is still active, this trial exceeded its host
  wall-clock `--trial-timeout`, and no prior subject failure was already decided; after
  cancelling and tearing down its runtime, record a host-written
  `OutcomeKind::Infrastructure` (`EvidenceClass::NotEvidence`) completion so the run and
  batch continue to remaining trials without stalling the shard or scoring the subject 0.
- `gradeEvidence`: normal execution, or a timeout that landed only during post-failure
  teardown after a subject failure was already established (preserving
  `a_subject_failure_is_never_retried`). -/
inductive TrialTerminationAction where
  | abandonForResume
  | recordTimeoutNotEvidence
  | gradeEvidence
  deriving DecidableEq, Repr

def trialTerminationAction (runCancelled trialTimedOut hasDecidedSubjectFailure : Bool) :
    TrialTerminationAction :=
  if runCancelled then .abandonForResume
  else if trialTimedOut && !hasDecidedSubjectFailure then .recordTimeoutNotEvidence
  else .gradeEvidence

/-- The outcome kind recorded by the host when a trial exceeds `--trial-timeout`. -/
def trialTimeoutOutcome : OutcomeKind := .infrastructure

theorem run_cancel_takes_precedence_over_trial_timeout
    (trialTimedOut hasDecidedSubjectFailure : Bool) :
    trialTerminationAction true trialTimedOut hasDecidedSubjectFailure = .abandonForResume := by
  simp [trialTerminationAction]

theorem decided_subject_failure_is_never_erased_by_timeout :
    trialTerminationAction false true true = .gradeEvidence := by
  rfl

theorem trial_timeout_records_not_evidence :
    trialTerminationAction false true false = .recordTimeoutNotEvidence ∧
    classify trialTimeoutOutcome none = .notEvidence := by
  decide

theorem trial_timeout_is_retryable_and_not_subject_causable :
    subjectCausable trialTimeoutOutcome none = false ∧
    attemptRetryable [some ⟨trialTimeoutOutcome, none⟩] = true := by
  decide

theorem normal_trial_grades_evidence (hasDecidedSubjectFailure : Bool) :
    trialTerminationAction false false hasDecidedSubjectFailure = .gradeEvidence := by
  rfl

/-- How one completed attempt updates the no-evidence circuit breaker.
A host `--trial-timeout` ends one runaway trial without blaming the harness or halting
unrelated trials in the run, so it holds `consecutive` unchanged rather than tripping
`ProviderDown`. -/
inductive BreakerDelta where
  | reset
  | hold
  | increment
  deriving DecidableEq, Repr

def breakerDelta (retryable providerAnswers trialTimedOut : Bool) : BreakerDelta :=
  if trialTimedOut then .hold
  else if !retryable then .reset
  else if providerAnswers then .increment
  else .hold

def breakerStep (consecutive : Nat) (retryable providerAnswers trialTimedOut : Bool) : Nat :=
  match breakerDelta retryable providerAnswers trialTimedOut with
  | .reset => 0
  | .hold => consecutive
  | .increment => consecutive + 1

theorem trial_timeout_never_advances_breaker (consecutive : Nat)
    (retryable providerAnswers : Bool) :
    breakerStep consecutive retryable providerAnswers true = consecutive := by
  simp [breakerStep, breakerDelta]

theorem breaker_step_without_timeout_matches_breaker_count (consecutive : Nat)
    (retryable providerAnswers : Bool) :
    breakerStep consecutive retryable providerAnswers false =
      breakerCount consecutive retryable providerAnswers := by
  cases retryable <;> cases providerAnswers <;> simp [breakerStep, breakerDelta, breakerCount]

/-- How eval freeze admits backend authentication with respect to
`node_oauth` / `node_oauth_pool` credentials on the launching home.

`allowsHostBash` is launcher-wide: true whenever any cell in the run or batch
enables host bash, because the launcher-side access-token broker runs as the
same OS user and must never coexist with host bash in any cell.
`containerized` is true when child trial processes run inside containers that
cannot reach the host loopback broker.

- `allowWithoutOauth`: `usesNodeOauth = false`; no subscription credential is
  brokered and no `node_oauth` divergence is recorded.
- `allowWithBrokeredOauth`: `usesNodeOauth = true`, `allowNodeOauth = true`,
  `hasOauthProvider = true`, `allowsHostBash = false`, `containerized = false`,
  and `hasMatchingCredentials = true`; freeze admits the cell via the
  launcher-side access-token broker (never persisting credentials in trial
  homes) and records a `node_oauth` divergence.
- `refuseNotAuthorized`: `usesNodeOauth = true` and `allowNodeOauth = false`;
  freeze fails closed.
- `refuseUnsupportedProvider`: `usesNodeOauth = true`, `allowNodeOauth = true`,
  and `hasOauthProvider = false`.
- `refuseHostBash`: `usesNodeOauth = true`, `allowNodeOauth = true`,
  `hasOauthProvider = true`, and `allowsHostBash = true`.
- `refuseContainerized`: `usesNodeOauth = true`, `allowNodeOauth = true`,
  `hasOauthProvider = true`, `allowsHostBash = false`, and
  `containerized = true`.
- `refuseMissingCredentials`: `usesNodeOauth = true`, `allowNodeOauth = true`,
  `hasOauthProvider = true`, `allowsHostBash = false`, `containerized = false`,
  and `hasMatchingCredentials = false`. -/
inductive NodeOauthFreezeDecision where
  | allowWithoutOauth
  | allowWithBrokeredOauth
  | refuseNotAuthorized
  | refuseUnsupportedProvider
  | refuseHostBash
  | refuseContainerized
  | refuseMissingCredentials
  deriving DecidableEq, Repr

def nodeOauthFreezeDecision
    (usesNodeOauth allowNodeOauth hasOauthProvider allowsHostBash containerized
      hasMatchingCredentials : Bool) :
    NodeOauthFreezeDecision :=
  if !usesNodeOauth then .allowWithoutOauth
  else if !allowNodeOauth then .refuseNotAuthorized
  else if !hasOauthProvider then .refuseUnsupportedProvider
  else if allowsHostBash then .refuseHostBash
  else if containerized then .refuseContainerized
  else if hasMatchingCredentials then .allowWithBrokeredOauth
  else .refuseMissingCredentials

theorem node_oauth_refused_by_default
    (hasOauthProvider allowsHostBash containerized hasMatchingCredentials : Bool) :
    nodeOauthFreezeDecision true false hasOauthProvider allowsHostBash containerized
      hasMatchingCredentials = .refuseNotAuthorized := by
  rfl

theorem node_oauth_refused_with_host_bash (containerized hasMatchingCredentials : Bool) :
    nodeOauthFreezeDecision true true true true containerized hasMatchingCredentials =
      .refuseHostBash := by
  rfl

theorem node_oauth_refused_in_container (hasMatchingCredentials : Bool) :
    nodeOauthFreezeDecision true true true false true hasMatchingCredentials =
      .refuseContainerized := by
  rfl

theorem node_oauth_requires_matching_credentials :
    nodeOauthFreezeDecision true true true false false false = .refuseMissingCredentials := by
  rfl

theorem node_oauth_decision_ignores_credentials_when_not_eligible
    (usesNodeOauth allowNodeOauth hasOauthProvider allowsHostBash containerized
      a b : Bool)
    (notEligible :
      !(usesNodeOauth && allowNodeOauth && hasOauthProvider && !allowsHostBash && !containerized) =
        true) :
    nodeOauthFreezeDecision usesNodeOauth allowNodeOauth hasOauthProvider allowsHostBash
      containerized a =
    nodeOauthFreezeDecision usesNodeOauth allowNodeOauth hasOauthProvider allowsHostBash
      containerized b := by
  cases usesNodeOauth <;> cases allowNodeOauth <;> cases hasOauthProvider <;>
    cases allowsHostBash <;> cases containerized <;>
    simp_all [nodeOauthFreezeDecision]

theorem node_oauth_allowed_iff
    (usesNodeOauth allowNodeOauth hasOauthProvider allowsHostBash containerized
      hasMatchingCredentials : Bool) :
    nodeOauthFreezeDecision
        usesNodeOauth allowNodeOauth hasOauthProvider allowsHostBash containerized
        hasMatchingCredentials =
      .allowWithBrokeredOauth ↔
      usesNodeOauth = true ∧
      allowNodeOauth = true ∧
      hasOauthProvider = true ∧
      allowsHostBash = false ∧
      containerized = false ∧
      hasMatchingCredentials = true := by
  cases usesNodeOauth <;> cases allowNodeOauth <;> cases hasOauthProvider <;>
    cases allowsHostBash <;> cases containerized <;> cases hasMatchingCredentials <;>
    simp [nodeOauthFreezeDecision]

theorem non_oauth_backend_never_uses_broker
    (allowNodeOauth hasOauthProvider allowsHostBash containerized hasMatchingCredentials : Bool) :
    nodeOauthFreezeDecision false allowNodeOauth hasOauthProvider allowsHostBash containerized
      hasMatchingCredentials = .allowWithoutOauth := by
  rfl

/-- Decision for an HTTP `/eval/*` request handled by `gents-host`.
Only the served Node or an identity NAC reports as its owner/admin may invoke
`/eval/*`, the target `node_did` (when supplied) must match the served node,
the runtime must be ready, and `allowHostBash` is unconditionally refused over
HTTP (host bash requires explicit CLI containment). -/
inductive EvalHostActionDecision where
  | allow
  | refuseUnauthorized
  | refuseNodeMismatch
  | refuseRuntimeNotReady
  | refuseHostBash
  deriving DecidableEq, Repr

def evalHostActionDecision
    (callerIsOwnerOrAdmin nodeMatches runtimeReady allowHostBash : Bool) :
    EvalHostActionDecision :=
  if !callerIsOwnerOrAdmin then .refuseUnauthorized
  else if !nodeMatches then .refuseNodeMismatch
  else if !runtimeReady then .refuseRuntimeNotReady
  else if allowHostBash then .refuseHostBash
  else .allow

theorem eval_host_action_requires_owner_or_admin
    (nodeMatches runtimeReady allowHostBash : Bool) :
    evalHostActionDecision false nodeMatches runtimeReady allowHostBash = .refuseUnauthorized := by
  simp [evalHostActionDecision]

theorem eval_host_action_unconditionally_refuses_host_bash
    (callerIsOwnerOrAdmin nodeMatches runtimeReady : Bool) :
    evalHostActionDecision callerIsOwnerOrAdmin nodeMatches runtimeReady true ≠ .allow := by
  cases callerIsOwnerOrAdmin <;> cases nodeMatches <;> cases runtimeReady <;> decide

theorem eval_host_action_allows_only_owner_matching_ready_without_bash
    (callerIsOwnerOrAdmin nodeMatches runtimeReady allowHostBash : Bool)
    (h : evalHostActionDecision callerIsOwnerOrAdmin nodeMatches runtimeReady allowHostBash = .allow) :
    callerIsOwnerOrAdmin = true ∧ nodeMatches = true ∧ runtimeReady = true ∧
      allowHostBash = false := by
  cases callerIsOwnerOrAdmin <;> cases nodeMatches <;> cases runtimeReady <;>
    cases allowHostBash <;> simp [evalHostActionDecision] at h ⊢

/-- Slot admission decision when `EvalRunSupervisor` admits a new eval run.
A `run_id` that is already active is refused idempotently before checking capacity;
otherwise admission succeeds only while `activeRuns < maxActiveRuns`. -/
inductive EvalRunLaunchSlotDecision where
  | admit
  | refuseDuplicateRunId
  | refuseAtCapacity
  deriving DecidableEq, Repr

def evalRunLaunchSlotDecision (activeRuns maxActiveRuns : Nat) (alreadyHeld : Bool) :
    EvalRunLaunchSlotDecision :=
  if alreadyHeld then .refuseDuplicateRunId
  else if activeRuns < maxActiveRuns then .admit
  else .refuseAtCapacity

theorem eval_launch_slot_refuses_duplicate_run_id (activeRuns maxActiveRuns : Nat) :
    evalRunLaunchSlotDecision activeRuns maxActiveRuns true = .refuseDuplicateRunId := by
  simp [evalRunLaunchSlotDecision]

theorem eval_launch_slot_bounds_concurrent_runs (activeRuns maxActiveRuns : Nat)
    (alreadyHeld : Bool)
    (h : evalRunLaunchSlotDecision activeRuns maxActiveRuns alreadyHeld = .admit) :
    alreadyHeld = false ∧ activeRuns < maxActiveRuns := by
  cases alreadyHeld with
  | true => simp [evalRunLaunchSlotDecision] at h
  | false =>
    simp only [evalRunLaunchSlotDecision, Bool.false_eq_true, ↓reduceIte] at h
    split at h
    · exact ⟨rfl, ‹activeRuns < maxActiveRuns›⟩
    · simp at h

theorem eval_launch_slot_refuses_at_or_above_capacity (activeRuns maxActiveRuns : Nat)
    (h : maxActiveRuns ≤ activeRuns) :
    evalRunLaunchSlotDecision activeRuns maxActiveRuns false = .refuseAtCapacity := by
  unfold evalRunLaunchSlotDecision
  have hnot : ¬ (activeRuns < maxActiveRuns) := Nat.not_lt.mpr h
  simp [hnot]

/-- The fewest and the most peered nodes a multi-node case declares. A case that
declares none runs one node. -/
def clusterMinNodes : Nat := 2
def clusterMaxNodes : Nat := 8

/-- How many nodes a case runs on, from the `nodes` it declares. The count is
total over what a definition can write, so a count that validation refuses
still names at least one node and never more than `clusterMaxNodes`. -/
def caseNodeCount (nodes : Option Nat) : Nat :=
  match nodes with
  | none => 1
  | some declared => max 1 (min declared clusterMaxNodes)

inductive CaseTopologyDecision where
  | admit
  | refuseNodeCount
  | refuseNodeReference
  deriving DecidableEq, Repr

/-- Whether a case's declared `nodes` and one 0-based node `reference` of it (a
stage's, capture's or fixture document's `node`, or the index of a
`$node_{i}_did`, `$node_{i}_peer_id` or `$node_{i}_p2p_addr` token) form a
topology a trial can run. The declared count is judged first: a reference is
read only against a count the case may declare. -/
def caseTopologyDecision (nodes reference : Option Nat) : CaseTopologyDecision :=
  if nodes.any (fun declared => decide (declared < clusterMinNodes ∨ clusterMaxNodes < declared))
  then .refuseNodeCount
  else if reference.any (fun index => decide (caseNodeCount nodes ≤ index))
  then .refuseNodeReference
  else .admit

theorem case_node_count_is_bounded (nodes : Option Nat) :
    1 ≤ caseNodeCount nodes ∧ caseNodeCount nodes ≤ clusterMaxNodes := by
  cases nodes <;> simp only [caseNodeCount, clusterMaxNodes] <;> omega

theorem an_admitted_count_is_the_node_count (declared : Nat) (reference : Option Nat)
    (admitted : caseTopologyDecision (some declared) reference = .admit) :
    caseNodeCount (some declared) = declared ∧
      clusterMinNodes ≤ declared ∧ declared ≤ clusterMaxNodes := by
  by_cases bounds : declared < clusterMinNodes ∨ clusterMaxNodes < declared
  · simp [caseTopologyDecision, bounds] at admitted
  · simp only [caseNodeCount, clusterMinNodes, clusterMaxNodes] at bounds ⊢
    omega

theorem an_admitted_reference_names_a_node_of_the_case (nodes : Option Nat) (index : Nat)
    (admitted : caseTopologyDecision nodes (some index) = .admit) :
    index < caseNodeCount nodes := by
  by_cases outside : caseNodeCount nodes ≤ index
  · unfold caseTopologyDecision at admitted
    split at admitted
    · cases admitted
    · simp [outside] at admitted
  · omega

theorem a_single_node_case_admits_only_node_zero (index : Nat) :
    caseTopologyDecision none (some index) = .admit ↔ index = 0 := by
  simp only [caseTopologyDecision, caseNodeCount, Option.any_none, Option.any_some]
  by_cases zero : index = 0 <;> simp [zero]

/-- What runs a trial's nodes: the `embedded` executor boots one runtime in the
evaluator's process, `inProcess` boots each node in the evaluator's process, and
`childProcess` spawns one `gents` process per node. -/
inductive TrialExecutorKind where
  | embedded
  | inProcess
  | childProcess
  deriving DecidableEq, Repr

def allExecutorKinds : List TrialExecutorKind := [.embedded, .inProcess, .childProcess]

inductive MultiNodeAdmission where
  | singleNode
  | dedicatedCluster
  | refuseExecutor
  | refuseContainerized
  deriving DecidableEq, Repr

/-- Whether a trial's case declares a cluster of peered nodes. -/
def multiNodeCase (nodeCount : Nat) : Bool := decide (clusterMinNodes ≤ nodeCount)

/-- Where a trial of `nodeCount` nodes runs. A cluster is the trial's own: its
nodes are provisioned for it, peered with one another and torn down with it,
so it never shares a pooled server.

External premise: the peers of a trial cluster reach one another over PINC on
host loopback, which only separate `gents` child processes on the host network
bind; a contained child runs with `--network none` and reaches no peer. -/
def multiNodeAdmission (nodeCount : Nat) (executor : TrialExecutorKind) (containerized : Bool) :
    MultiNodeAdmission :=
  if !multiNodeCase nodeCount then .singleNode
  else if executor != .childProcess then .refuseExecutor
  else if containerized then .refuseContainerized
  else .dedicatedCluster

theorem a_single_node_trial_runs_wherever_it_ran (nodeCount : Nat) (executor : TrialExecutorKind)
    (containerized : Bool) (single : multiNodeCase nodeCount = false) :
    multiNodeAdmission nodeCount executor containerized = .singleNode := by
  simp [multiNodeAdmission, single]

theorem a_multi_node_case_never_runs_as_one_node (nodeCount : Nat) (executor : TrialExecutorKind)
    (containerized : Bool) (multi : multiNodeCase nodeCount = true) :
    multiNodeAdmission nodeCount executor containerized ≠ .singleNode := by
  cases executor <;> cases containerized <;> simp [multiNodeAdmission, multi]

theorem a_cluster_runs_only_as_uncontained_child_processes (nodeCount : Nat)
    (executor : TrialExecutorKind) (containerized : Bool) :
    multiNodeAdmission nodeCount executor containerized = .dedicatedCluster ↔
      multiNodeCase nodeCount = true ∧ executor = .childProcess ∧ containerized = false := by
  cases executor <;> cases containerized <;> cases multi : multiNodeCase nodeCount <;>
    simp [multiNodeAdmission, multi]

inductive SettleNodeObservation where
  | counted
  | departed
  | unobservable
  deriving DecidableEq, Repr

/-- How one node of a settling cluster enters an observation of quiescence, from
whether its runtime is `running` once the read of its trial requests returned and
whether that read succeeded.

- `counted`: its requests are summed into the observation, so one that blocks
  (`requestBlocksQuiescence`) or is new restarts the quiet window for every node.
- `departed`: its runtime stopped, by the case or by a crash; it runs nothing and
  claims nothing, so its requests neither block nor restart the window.
- `unobservable`: it is running and could not be read; the cluster is not known
  to be quiet, the settle ends as an error and never as settled. -/
def settleNodeObservation (running readSucceeded : Bool) : SettleNodeObservation :=
  if !running then .departed
  else if readSucceeded then .counted
  else .unobservable

theorem a_running_node_is_never_assumed_quiet (readSucceeded : Bool) :
    settleNodeObservation true readSucceeded ≠ .departed := by
  cases readSucceeded <;> simp [settleNodeObservation]

theorem a_departed_node_is_never_an_error (readSucceeded : Bool) :
    settleNodeObservation false readSucceeded = .departed := by
  rfl

theorem only_a_read_node_is_counted (running readSucceeded : Bool) :
    settleNodeObservation running readSucceeded = .counted ↔
      running = true ∧ readSucceeded = true := by
  cases running <;> cases readSucceeded <;> simp [settleNodeObservation]

end Eval
